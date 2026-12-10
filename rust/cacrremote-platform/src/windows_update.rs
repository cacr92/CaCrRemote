//! Windows update helper work, from
//! `platform/windows/updater/update_platform.cpp`.
//!
//! The coordinator and the elevated installer are the same relocated helper:
//! the GUI stages a copy beside the download, and that copy asks for UAC and
//! installs the NSIS package. These are the file, registry, process and
//! installer calls both halves share.

use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, ERROR_SERVICE_DOES_NOT_EXIST,
    INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AllocateAndInitializeSid, CheckTokenMembership, FreeSid, GetAce, GetTokenInformation,
    IsWellKnownSid, TokenUser, WinBuiltinAdministratorsSid, ACCESS_ALLOWED_ACE,
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
    SECURITY_NT_AUTHORITY, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    StartServiceW, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED, SERVICE_STOP_PENDING,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, DOMAIN_ALIAS_RID_ADMINS, SECURITY_BUILTIN_DOMAIN_RID,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexExW, CreateProcessW, GetCurrentProcess, GetExitCodeProcess, OpenProcess,
    OpenProcessToken, QueryFullProcessImageNameW, WaitForSingleObject, CREATE_NO_WINDOW,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, STARTUPINFOW,
    SYNCHRONIZATION_SYNCHRONIZE,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_ProgramData, SHGetKnownFolderPath, ShellExecuteExW,
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    SHELLEXECUTEINFOW_0,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use sha2::{Digest as _, Sha256};

const SERVICE_NAME: &str = "CaCrRemoteService";
const UNINSTALL_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\CaCrRemote";

/// The application executable also acts as the update helper; the GUI stages
/// a copy in its private job directory, so the installed one can be replaced.
pub fn helper_path(application: &Path) -> PathBuf {
    application.to_path_buf()
}

pub fn executable_path() -> PathBuf {
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: the buffer is writable and its length is passed in characters.
    let length = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buffer.as_mut_ptr(), 32_768) };
    if length == 0 || length as usize >= buffer.len() {
        return PathBuf::new();
    }
    PathBuf::from(OsString::from_wide(&buffer[..length as usize]))
}

/// Only the installer owns this value; a portable directory can never become
/// a destination for an elevated update.
pub fn supported_installation(application: &Path) -> bool {
    if !helper_path(application).is_file() {
        return false;
    }
    let Some(directory) = install_location() else {
        return false;
    };
    normalized(&directory.join("CaCrRemote.exe")) == normalized(application)
}

/// The installer's `InstallLocation`. Current installers write the 64-bit
/// view; older ones wrote under WOW6432Node, so both are accepted.
fn install_location() -> Option<PathBuf> {
    let subkey = wide(OsStr::new(UNINSTALL_KEY));
    let value = wide(OsStr::new("InstallLocation"));
    for flags in [RRF_RT_REG_SZ, RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY] {
        let mut buffer = vec![0u16; 32_768];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the output buffer and its byte length are valid.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == 0 {
            let text = text(&buffer);
            if !text.is_empty() {
                return Some(PathBuf::from(text));
            }
        }
    }
    None
}

fn normalized(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_lowercase()
}

pub fn is_privileged() -> bool {
    let mut sid = std::ptr::null_mut();
    // SAFETY: SECURITY_NT_AUTHORITY is a valid authority and both subauthority
    // values are the documented Administrators alias.
    if unsafe {
        AllocateAndInitializeSid(
            &SECURITY_NT_AUTHORITY,
            2,
            SECURITY_BUILTIN_DOMAIN_RID as u32,
            DOMAIN_ALIAS_RID_ADMINS as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut sid,
        )
    } == 0
    {
        return false;
    }
    let mut member = 0;
    // SAFETY: `sid` came from AllocateAndInitializeSid; a null token means the
    // calling thread's own token.
    let result = unsafe { CheckTokenMembership(std::ptr::null_mut(), sid, &mut member) };
    // SAFETY: `sid` is still the allocation above.
    unsafe { FreeSid(sid) };
    result != 0 && member != 0
}

/// A fresh directory with an ACL that only this user and the system can reach.
pub fn private_directory() -> Result<PathBuf, String> {
    let folder = if is_privileged() {
        &FOLDERID_ProgramData
    } else {
        &FOLDERID_LocalAppData
    };
    let mut base = std::ptr::null_mut();
    // SAFETY: the known-folder id is valid and the output pointer is writable.
    if unsafe { SHGetKnownFolderPath(folder, 0, std::ptr::null_mut(), &mut base) } < 0
        || base.is_null()
    {
        return Err("Cannot locate update storage".to_string());
    }
    let base_text = take_wide(base);
    // SAFETY: SHGetKnownFolderPath allocated `base` with CoTaskMemAlloc.
    unsafe { CoTaskMemFree(base.cast()) };
    let directory = PathBuf::from(base_text).join(format!("CaCrRemote-update-{}", random_id()));

    let acl = if is_privileged() {
        "O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".to_string()
    } else {
        format!(
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{})",
            current_user_sid()?
        )
    };
    let acl_wide = wide(OsStr::new(&acl));
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the SDDL text is NUL-terminated and the descriptor is writable.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl_wide.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err("Cannot protect update storage".to_string());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let directory_wide = wide(directory.as_os_str());
    // SAFETY: the path and attributes are valid for the call.
    let created = unsafe { CreateDirectoryW(directory_wide.as_ptr(), &attributes) };
    // SAFETY: the descriptor came from the conversion above.
    unsafe { LocalFree(descriptor) };
    if created == 0 {
        return Err("Cannot create private update directory".to_string());
    }
    Ok(directory)
}

fn current_user_sid() -> Result<String, String> {
    let mut token = std::ptr::null_mut();
    // SAFETY: the current process token is borrowed only for the query.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err("Cannot read update owner".to_string());
    }
    let mut length = 0;
    // SAFETY: a null buffer asks for the required length only.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut length) };
    let mut data = vec![0u8; length as usize];
    // SAFETY: `data` has the length the previous call asked for.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            data.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    };
    // SAFETY: `token` is the handle opened above.
    unsafe { CloseHandle(token) };
    if read == 0 {
        return Err("Cannot read update owner".to_string());
    }
    // SAFETY: GetTokenInformation filled a TOKEN_USER at the start of `data`;
    // read_unaligned tolerates the byte buffer's weaker alignment.
    let user: TOKEN_USER = unsafe { std::ptr::read_unaligned(data.as_ptr().cast()) };
    let mut text = std::ptr::null_mut();
    // SAFETY: the SID pointer belongs to `data`, which is still alive.
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 || text.is_null() {
        return Err("Cannot format update owner".to_string());
    }
    let value = take_wide(text);
    // SAFETY: ConvertSidToStringSidW allocated the string with LocalAlloc.
    unsafe { LocalFree(text.cast()) };
    Ok(value)
}

/// Elevated coordinators only write to a directory owned by Administrators,
/// never one a caller controls with reparse points or writable ACLs.
pub fn owned_job_directory(job: &Path) -> bool {
    if !is_privileged() {
        return true;
    }
    let path = wide(job.as_os_str());
    let mut owner = std::ptr::null_mut();
    let mut dacl = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the path is NUL-terminated and every output pointer is writable.
    let status = unsafe {
        GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return false;
    }
    // SAFETY: a successful call returned a valid owner SID and ACL.
    // SAFETY: a successful call returned a valid owner SID.
    let owned =
        unsafe { !owner.is_null() && IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0 };
    let mut safe = owned && !dacl.is_null();
    if safe {
        // SAFETY: `dacl` is the DACL the call returned.
        let acl = unsafe { &*dacl };
        for index in 0..acl.AceCount as u32 {
            let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `acl` is valid and the output pointer is writable.
            if unsafe { GetAce(acl, index, &mut raw) } == 0 || raw.is_null() {
                safe = false;
                break;
            }
            // SAFETY: GetAce returned a pointer to one ACE.
            let ace = unsafe { &*(raw as *const ACCESS_ALLOWED_ACE) };
            // SAFETY: the ACE's SID starts at SidStart; IsWellKnownSid only
            // reads within this ACE.
            let well_known = |kind| unsafe {
                IsWellKnownSid(std::ptr::addr_of!(ace.SidStart) as *mut _, kind) != 0
            };
            if ace.Header.AceType as u32 != ACCESS_ALLOWED_ACE_TYPE
                || (!well_known(WinBuiltinAdministratorsSid)
                    && !well_known(windows_sys::Win32::Security::WinLocalSystemSid))
            {
                safe = false;
                break;
            }
        }
    }
    // SAFETY: the descriptor came from GetNamedSecurityInfoW.
    unsafe { LocalFree(descriptor.cast()) };
    safe
}

pub fn launch(executable: &Path, arguments: &[String]) -> Result<(), String> {
    let executable_wide = wide(executable.as_os_str());
    let mut command = command_line(executable, arguments);
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process: windows_sys::Win32::System::Threading::PROCESS_INFORMATION =
        // SAFETY: PROCESS_INFORMATION is plain integers and pointers; zero is
        // the empty value the API fills in.
        unsafe { std::mem::zeroed() };
    let directory = executable.parent().map(|path| wide(path.as_os_str()));
    let directory = directory
        .as_ref()
        .map_or(std::ptr::null(), |path| path.as_ptr());
    // SAFETY: every pointer outlives the call; both command buffers are
    // writable/valid and the output structure is writable.
    let started = unsafe {
        CreateProcessW(
            executable_wide.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            directory,
            &startup,
            &mut process,
        )
    };
    if started == 0 {
        return Err("Cannot start update process".to_string());
    }
    // SAFETY: the returned handles are owned here and closed once.
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

fn run(executable: &Path, arguments: &[String], elevate: bool) -> Result<i32, String> {
    let file = wide(executable.as_os_str());
    let parameters = wide(OsStr::new(&arguments_line(arguments)));
    let verb = wide(OsStr::new(if elevate { "runas" } else { "open" }));
    let directory = executable.parent().map(|path| wide(path.as_os_str()));
    let info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: std::ptr::null_mut(),
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: parameters.as_ptr(),
        lpDirectory: directory
            .as_ref()
            .map_or(std::ptr::null(), |path| path.as_ptr()),
        nShow: SW_HIDE,
        hInstApp: std::ptr::null_mut(),
        lpIDList: std::ptr::null_mut(),
        lpClass: std::ptr::null(),
        hkeyClass: std::ptr::null_mut(),
        dwHotKey: 0,
        Anonymous: SHELLEXECUTEINFOW_0 {
            hIcon: std::ptr::null_mut(),
        },
        hProcess: std::ptr::null_mut(),
    };
    let mut info = info;
    // SAFETY: the structure and every pointed-to buffer outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 || info.hProcess.is_null() {
        return Err("Installation authorization was cancelled or could not start".to_string());
    }
    // SAFETY: the process handle came from the call above.
    unsafe { WaitForSingleObject(info.hProcess, u32::MAX) };
    let mut code = 1;
    // SAFETY: `info.hProcess` is a live process handle.
    unsafe { GetExitCodeProcess(info.hProcess, &mut code) };
    // SAFETY: the handle is closed once here.
    unsafe { CloseHandle(info.hProcess) };
    Ok(code as i32)
}

pub fn run_elevated(executable: &Path, job: &Path) -> Result<i32, String> {
    run(executable, &["--install".to_string(), path_text(job)], true)
}

/// Wait until no process runs the installed application, up to 45 seconds.
pub fn wait_for_application_exit(application: &Path) -> Result<(), String> {
    stop_service()?;
    let expected = normalized(application);
    let file = application
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let mut running = false;
        // SAFETY: the snapshot handle is closed below; a failure is an error.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err("Cannot enumerate application processes".to_string());
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: the snapshot and entry are valid.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            let name = text(&entry.szExeFile);
            if name.to_lowercase() == file {
                // SAFETY: the process id comes from the snapshot entry.
                let process = unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                        0,
                        entry.th32ProcessID,
                    )
                };
                if process.is_null() {
                    running = true;
                } else {
                    let mut image = vec![0u16; 32_768];
                    let mut length = image.len() as u32;
                    // SAFETY: the buffers are valid for the call.
                    let queried = unsafe {
                        QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut length)
                    };
                    // An unreadable image still counts as running; a readable
                    // one counts only when it is the installed application and
                    // has not exited yet.
                    if queried == 0
                        || (normalized(Path::new(&text(&image[..length as usize]))) == expected
                            // SAFETY: the handle is live and polled without blocking.
                            && unsafe { WaitForSingleObject(process, 0) } == WAIT_TIMEOUT)
                    {
                        running = true;
                    }
                    // SAFETY: the handle is closed once here.
                    unsafe { CloseHandle(process) };
                }
            }
            // SAFETY: the snapshot and entry remain valid.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: the snapshot is closed once here.
        unsafe { CloseHandle(snapshot) };
        if !running {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("CaCrRemote is still running in this or another session".to_string());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// NSIS requires `/D` to be the final argument, without quotes around its value.
pub fn install_package(package: &Path, application: &Path) -> Result<(), String> {
    let package_wide = wide(package.as_os_str());
    let directory = application.parent().unwrap_or_else(|| Path::new(""));
    let text = format!(
        "{} /S /CACRREMOTE_UPDATE /D={}",
        quote(&path_text(package)),
        path_text(directory)
    );
    let mut command = wide(OsStr::new(&text));
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process: windows_sys::Win32::System::Threading::PROCESS_INFORMATION =
        // SAFETY: plain pointers and integers; zero is the empty value.
        unsafe { std::mem::zeroed() };
    let working = package.parent().map(|path| wide(path.as_os_str()));
    // SAFETY: every pointer outlives the call and outputs are writable.
    let started = unsafe {
        CreateProcessW(
            package_wide.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            working
                .as_ref()
                .map_or(std::ptr::null(), |path| path.as_ptr()),
            &startup,
            &mut process,
        )
    };
    if started == 0 {
        return Err("Cannot start CaCrRemote installer".to_string());
    }
    // SAFETY: the process handle is live and waited on once.
    unsafe { WaitForSingleObject(process.hProcess, u32::MAX) };
    let mut code = 1;
    // SAFETY: `process.hProcess` is a live handle.
    unsafe { GetExitCodeProcess(process.hProcess, &mut code) };
    // SAFETY: both returned handles are closed once here.
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    if code != 0 {
        return Err(format!("CaCrRemote installer failed: {code}"));
    }
    Ok(())
}

pub fn restart(application: &Path, _arguments: &[String]) -> Result<(), String> {
    launch(application, &[])
}

/// Held read-only across UAC and installation, so the relocated helper cannot
/// be replaced while it is about to run.
pub fn pin_helper(helper: &Path) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(helper)
        .map_err(|_| "Cannot lock update helper".to_string())
}

static SERVICE_WAS_RUNNING: AtomicBool = AtomicBool::new(false);

fn stop_service() -> Result<(), String> {
    // SAFETY: a null machine name and database name select the local manager.
    let manager = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return Err("Cannot query CaCrRemote service".to_string());
    }
    let name = wide(OsStr::new(SERVICE_NAME));
    // SAFETY: `manager` is open and the service name is NUL-terminated.
    let service =
        unsafe { OpenServiceW(manager, name.as_ptr(), SERVICE_STOP | SERVICE_QUERY_STATUS) };
    // SAFETY: `manager` is closed once here.
    let error = unsafe { GetLastError() };
    unsafe { CloseServiceHandle(manager) };
    if service.is_null() {
        return if error == ERROR_SERVICE_DOES_NOT_EXIST {
            Ok(())
        } else {
            Err("Cannot open CaCrRemote service".to_string())
        };
    }
    let mut status: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
    let mut bytes = 0;
    // SAFETY: the status buffer and its byte length are valid.
    if unsafe {
        QueryServiceStatusEx(
            service,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut bytes,
        )
    } == 0
    {
        // SAFETY: `service` is closed once here.
        unsafe { CloseServiceHandle(service) };
        return Err("Cannot query CaCrRemote service state".to_string());
    }
    SERVICE_WAS_RUNNING.store(
        status.dwCurrentState == SERVICE_RUNNING || status.dwCurrentState == SERVICE_START_PENDING,
        Ordering::SeqCst,
    );
    let mut ignored: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    if status.dwCurrentState != SERVICE_STOPPED
        && status.dwCurrentState != SERVICE_STOP_PENDING
        // SAFETY: `service` is open and the status output is writable.
        && unsafe { ControlService(service, SERVICE_CONTROL_STOP, &mut ignored) } == 0
    {
        // SAFETY: `service` is closed once here.
        unsafe { CloseServiceHandle(service) };
        return Err("Cannot stop CaCrRemote service".to_string());
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        // SAFETY: the status buffer and length are valid.
        if unsafe {
            QueryServiceStatusEx(
                service,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut bytes,
            )
        } == 0
        {
            break;
        }
        if status.dwCurrentState == SERVICE_STOPPED {
            // SAFETY: `service` is closed once here.
            unsafe { CloseServiceHandle(service) };
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // SAFETY: `service` is closed once here.
    unsafe { CloseServiceHandle(service) };
    Err("CaCrRemote service did not stop".to_string())
}

pub fn restore_services() {
    if !SERVICE_WAS_RUNNING.swap(false, Ordering::SeqCst) {
        return;
    }
    // SAFETY: a null machine name selects the local manager.
    let manager = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return;
    }
    let name = wide(OsStr::new(SERVICE_NAME));
    // SAFETY: the manager is open and the name is NUL-terminated.
    let service = unsafe { OpenServiceW(manager, name.as_ptr(), SERVICE_START) };
    if !service.is_null() {
        // SAFETY: the service handle is open and no arguments are passed.
        unsafe {
            StartServiceW(service, 0, std::ptr::null());
            CloseServiceHandle(service);
        }
    }
    // SAFETY: the manager is closed once here.
    unsafe { CloseServiceHandle(manager) };
}

/// Held by the coordinator so a second update cannot start mid-install.
pub struct MaintenanceLock {
    handle: *mut std::ffi::c_void,
}

impl MaintenanceLock {
    pub fn new(application: &Path) -> Result<Self, String> {
        let name = wide(OsStr::new(&lock_name(application)));
        // SAFETY: the name is NUL-terminated; the handle is owned by the lock.
        let handle = unsafe {
            CreateMutexExW(
                std::ptr::null(),
                name.as_ptr(),
                0,
                SYNCHRONIZATION_SYNCHRONIZE,
            )
        };
        // SAFETY: the mutex was just created; GetLastError describes that call.
        let error = unsafe { GetLastError() };
        if handle.is_null() || error == ERROR_ALREADY_EXISTS {
            if !handle.is_null() {
                // SAFETY: the handle was created just above.
                unsafe { CloseHandle(handle) };
            }
            return Err("An update is already running".to_string());
        }
        Ok(Self { handle })
    }
}

impl Drop for MaintenanceLock {
    fn drop(&mut self) {
        // SAFETY: the handle was created in `new` and is closed once here.
        unsafe { CloseHandle(self.handle) };
    }
}

fn lock_name(application: &Path) -> String {
    let digest = Sha256::digest(normalized(application).as_bytes());
    format!("Global\\CaCrRemoteUpdate-{}", hex(&digest))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    text
}

fn random_id() -> String {
    let first = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let second = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    format!("{first:016x}{second:016x}")
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn text(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(buffer.len());
    OsString::from_wide(&buffer[..end])
        .to_string_lossy()
        .into_owned()
}

fn take_wide(pointer: *mut u16) -> String {
    let mut length = 0;
    // SAFETY: the caller guarantees a NUL-terminated allocation.
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: the same allocation, read up to its terminator.
    OsString::from_wide(unsafe { std::slice::from_raw_parts(pointer, length) })
        .to_string_lossy()
        .into_owned()
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn command_line(executable: &Path, arguments: &[String]) -> Vec<u16> {
    wide(OsStr::new(&format!(
        "{} {}",
        quote(&path_text(executable)),
        arguments_line(arguments)
    )))
}

fn arguments_line(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| quote(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote(value: &str) -> String {
    let mut result = String::from("\"");
    let mut slashes = 0;
    for character in value.chars() {
        if character == '\\' {
            slashes += 1;
            continue;
        }
        let count = if character == '"' {
            slashes * 2 + 1
        } else {
            slashes
        };
        for _ in 0..count {
            result.push('\\');
        }
        slashes = 0;
        result.push(character);
    }
    for _ in 0..slashes * 2 {
        result.push('\\');
    }
    result.push('"');
    result
}

#[cfg(test)]
mod tests {
    use super::{arguments_line, helper_path, lock_name, quote};
    use std::path::Path;

    #[test]
    fn quoting_matches_the_windows_arguments_rules() {
        assert_eq!(quote("plain"), "\"plain\"");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("a\\"), "\"a\\\\\"");
        assert_eq!(quote("a\\\"b"), "\"a\\\\\\\"b\"");
        assert_eq!(arguments_line(&["--install".to_string()]), "\"--install\"");
    }

    #[test]
    fn the_application_executable_is_the_helper() {
        assert_eq!(
            helper_path(Path::new("C:\\Program Files\\CaCrRemote\\CaCrRemote.exe")),
            Path::new("C:\\Program Files\\CaCrRemote\\CaCrRemote.exe")
        );
    }

    #[test]
    fn the_maintenance_lock_is_scoped_by_a_sha256_name() {
        let name = lock_name(Path::new("C:\\Program Files\\CaCrRemote\\CaCrRemote.exe"));
        assert!(name.starts_with("Global\\CaCrRemoteUpdate-"));
        let digest = name.trim_start_matches("Global\\CaCrRemoteUpdate-");
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
