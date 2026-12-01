/*
* This program and the accompanying materials are made available under the terms of the
* Eclipse Public License v2.0 which accompanies this distribution, and is available at
* https://www.eclipse.org/legal/epl-v20.html
*
* SPDX-License-Identifier: EPL-2.0
*
* Copyright Contributors to the Zowe Project.
*
*/

// Functions related to the manipulation of processes.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(target_family = "windows")]
use std::os::windows::process::CommandExt;

extern crate sysinfo;
use sysinfo::{Pid, ProcessRefreshKind, System, UpdateKind};

extern crate simple_error;
use simple_error::SimpleError;

// Zowe daemon executable modules
use crate::defs::*;
use crate::util::*;

/**
 * Get the command shell under which we are running.
 *
 * @returns A Result, which upon success contains a tuple:
 *          The first item is the type of the command shell
 *          The second item is the name of the process for that command shell.
 *
 *          Upon failure the Result contains a SimpleError.
 */
pub fn proc_get_cmd_shell() -> Result<(CmdShell, String), SimpleError> {
    let my_pid: Pid = Pid::from_u32(std::process::id());

    // Refresh only our process and its parent instead of scanning the entire system.
    let mut sys = System::new();
    if !sys.refresh_process(my_pid) {
        return Err(SimpleError::new(
            "Unable to find our current process in the process list.",
        ));
    }
    let my_parent_pid: Pid = match sys.process(my_pid).and_then(|p| p.parent()) {
        Some(parent_id) => parent_id,
        None => {
            return Err(SimpleError::new(
                "Got invalid parent process ID from the process list.",
            ));
        }
    };

    if !sys.refresh_process(my_parent_pid) {
        return Err(SimpleError::new(
            "Unable to find our parent process in the process list.",
        ));
    }
    let par_process = sys.process(my_parent_pid).ok_or_else(|| {
        SimpleError::new("Unable to find our parent process in the process list.")
    })?;
    let cmd_shell_nm = par_process.name().to_string();
    let cmd_shell_lower = cmd_shell_nm.to_lowercase();

    // Set any known command shell name
    let cmd_shell_type = if cmd_shell_lower.starts_with("bash") {
        CmdShell::Bash
    } else if cmd_shell_lower.starts_with("sh") {
        CmdShell::Sh
    } else if cmd_shell_lower.starts_with("ksh") {
        CmdShell::Korn
    } else if cmd_shell_lower.starts_with("zsh") {
        CmdShell::Zshell
    } else if cmd_shell_lower.starts_with("csh") {
        CmdShell::Cshell
    } else if cmd_shell_lower.starts_with("tcsh") {
        CmdShell::Tenex
    } else if cmd_shell_lower.starts_with("pwsh") {
        CmdShell::PowerShellDotNet
    } else if cmd_shell_lower.starts_with("powershell") {
        CmdShell::PowerShellExe
    } else if cmd_shell_lower.starts_with("cmd") {
        CmdShell::WindowsCmd
    } else {
        CmdShell::Unknown
    };

    Ok((cmd_shell_type, cmd_shell_nm))
}

/**
 * Get information about any daemon process that is running
 * for the current user ID.
 *
 * @returns A structure containing properties about the daemon process.
 *          It includes such information as:
 *          - Is a zowe daemon currently running?
 *          - Name of the process
 *          - Process ID
 *          - Command used to run the process
 */
pub fn proc_get_daemon_info() -> DaemonProcInfo {
    // Only inspect the daemon PID recorded for this user; avoid scanning all processes.
    if let Some(daemon_pid) = read_pid_for_user() {
        let mut sys = System::new();
        if sys.refresh_process_specifics(
            daemon_pid,
            ProcessRefreshKind::new().with_cmd(UpdateKind::Always),
        ) && let Some(next_process) = sys.process(daemon_pid)
            && next_process.name().to_lowercase().contains("node")
            && next_process.cmd().len() > 2
            && next_process.cmd()[1].to_lowercase().contains("zowe")
            && next_process.cmd()[2].to_lowercase() == LAUNCH_DAEMON_OPTION
        {
            // convert the process's command line from a vector to a string
            let mut proc_cmd: String = String::new();
            for cmd_part in next_process.cmd() {
                proc_cmd.push_str(cmd_part);
                proc_cmd.push(' ');
            }

            // return the info for the daemon that belongs to the current user
            return DaemonProcInfo {
                is_running: true,
                name: next_process.name().to_string(),
                pid: daemon_pid.to_string(),
                cmd: proc_cmd,
            };
        }
    }
    DaemonProcInfo {
        is_running: false,
        name: "no name".to_string(),
        pid: "no pid".to_string(),
        cmd: "no cmd".to_string(),
    }
}

/**
 * Read the process ID for a daemon running for the current user from
 * the pid file of the current user.
 *
 * @returns The Pid of the daemon for the current user.
 *          Returns None if no daemon is running for the user.
 */
fn read_pid_for_user() -> Option<sysinfo::Pid> {
    // form that path name for the daemon pid file
    let mut pid_file_path: PathBuf;
    match util_get_daemon_dir() {
        Ok(ok_val) => pid_file_path = ok_val,
        Err(_err_val) => {
            return None;
        }
    }
    pid_file_path.push("daemon_pid.json");

    if !pid_file_path.exists() {
        // A daemon pid file does not exist, but that is ok.
        return None;
    }

    // read in the pid file contents
    let pid_file: File = match File::open(&pid_file_path) {
        Ok(ok_val) => ok_val,
        Err(err_val) => {
            // we should not continue if we cannot open an existing pid file
            eprintln!(
                "Unable to open file = {}\nDetails = {}",
                pid_file_path.display(),
                err_val
            );
            std::process::exit(EXIT_CODE_FILE_IO_ERROR);
        }
    };
    let pid_reader = BufReader::new(pid_file);
    let daemon_pid_for_user: DaemonPidForUser = match serde_json::from_reader(pid_reader) {
        Ok(ok_val) => ok_val,
        Err(err_val) => {
            // we should not continue if we cannot read an existing pid file
            eprintln!(
                "Unable to read file = {}\nDetails = {}",
                pid_file_path.display(),
                err_val
            );
            std::process::exit(EXIT_CODE_FILE_IO_ERROR);
        }
    };

    let executor = util_get_username();

    if daemon_pid_for_user.user != executor {
        // our pid file should only contain our own user name
        eprintln!(
            "User name of '{}' in file '{}' does not match current user = '{}'.",
            daemon_pid_for_user.user,
            pid_file_path.display(),
            executor
        );
        std::process::exit(EXIT_CODE_CANT_CONVERT_JSON);
    }
    Some(Pid::from_u32(daemon_pid_for_user.pid as u32))
}

/**
 * Start the zowe daemon.
 *
 * @param njs_zowe_path
 *      Full path to the NodeJS zowe command.
 *
 * @returns
 *      The command that was used to start the daemon (for display purposes).
 *
 * Here are alternate programming options for implementing this function that have been tried.
 *
 * On windows:
 *      If we run cmd with vec!["/C", njs_zowe_path, "--daemon", "&&", "exit"]
 *      we get no window, no color, and no escape characters.
 *      The 'exit' command hangs. You must type exit AND control-C, or
 *      click the X button on your original command window.
 *      When you do terminate your command window, the daemon automatically terminates.
 *
 *      If we run cmd with vec!["/C", "start", "", "/b", njs_zowe_path, "--daemon"];
 *      we get no window, no color, and no escape characters.
 *      The 'exit' command hangs. You must click the X button on your original command window.
 *      When you do terminate your command window, the daemon automatically terminates.
 *      Anything other than an empty title in the start command fails.
 *
 *      If we run cmd with vec!["/C", "start", "", "/MIN", njs_zowe_path, "--daemon"];
 *      we launch a minimized window on the task bar.
 *      CMD.exe and PowerShell show escape characters for color.
 *      All shells look fine in ConEmu.
 *      You must separately exit the daemon window.
 *      Anything other than an empty title in the start command fails.
 *
 *      If you use Stdio::inherit(), CMD and PowerShell show escape characters for color.
 *      If use use Stdio::null(), you get no color. Some commands still show color on windows,
 *      which produce escape characters. That is why we use the FORCE_COLOR=0 env variable on windows.
 *
 * On Linux:
 *      If you use Stdio::inherit(), you get double output. If use use Stdio::null(), you get no color.
 */

pub fn proc_start_daemon(njs_zowe_path: &str) -> String {
    eprintln!("Starting a background process to increase performance ...");

    let daemon_arg = LAUNCH_DAEMON_OPTION;
    let mut cmd = Command::new(njs_zowe_path);

    // Uses creation flags from https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags
    // Flags are CREATE_NO_WINDOW, CREATE_NEW_PROCESS_GROUP, and CREATE_UNICODE_ENVIRONMENT
    #[cfg(target_family = "windows")]
    cmd.creation_flags(0x08000600);

    cmd.arg(daemon_arg)
       .stdout(Stdio::null())
       .stderr(Stdio::null());

    match cmd.spawn()
    {
        Ok(_unused) => { /* nothing to do */ }
        Err(error) => {
            eprintln!(
                "Failed to start the following process:\n    {} {}",
                njs_zowe_path, daemon_arg
            );
            eprintln!("Due to this error:\n    {}", error);
            std::process::exit(EXIT_CODE_CANNOT_START_DAEMON);
        }
    };

    // return the command that we run (for display purposes)
    let mut cmd_to_show: String = njs_zowe_path.to_owned();
    cmd_to_show.push(' ');
    cmd_to_show.push_str(daemon_arg);
    cmd_to_show
}
