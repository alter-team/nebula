use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::OnceLock;
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, LocalFree, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess,
    OpenProcessToken, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

pub const EXIT_TERM: u32 = 143;
pub const EXIT_KILL: u32 = 137;

struct Handle(HANDLE);

unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn open_process(pid: u32, access: u32) -> Option<Handle> {
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(access, 0, pid) };
    (!h.is_null()).then_some(Handle(h))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn from_wide_ptr(p: *const u16) -> String {
    let mut len = 0;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

pub fn random_fill(buf: &mut [u8]) -> io::Result<()> {
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed: {status:#x}"
        )));
    }
    Ok(())
}

pub fn alive(pid: u32) -> bool {
    let Some(h) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
        return false;
    };
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(h.0, &mut code) != 0 && code == 259 }
}

pub fn command_line(pid: u32) -> Option<String> {
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut len = 0u32;
    unsafe {
        NtQueryInformationProcess(
            h.0,
            ProcessCommandLineInformation,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
    }
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8) + 1];
    let status = unsafe {
        NtQueryInformationProcess(
            h.0,
            ProcessCommandLineInformation,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 8) as u32,
            &mut len,
        )
    };
    if status < 0 {
        return None;
    }
    let us = unsafe { &*(buf.as_ptr() as *const UNICODE_STRING) };
    if us.Buffer.is_null() {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(us.Buffer, us.Length as usize / 2) };
    Some(String::from_utf16_lossy(text))
}

pub fn split_command_line(cmdline: &str) -> Vec<String> {
    if cmdline.trim().is_empty() {
        return Vec::new();
    }
    let w = wide(cmdline);
    let mut n = 0i32;
    let argv = unsafe { CommandLineToArgvW(w.as_ptr(), &mut n) };
    if argv.is_null() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n.max(0) as usize);
    for i in 0..n.max(0) as usize {
        out.push(unsafe { from_wide_ptr(*argv.add(i)) });
    }
    unsafe {
        LocalFree(argv as *mut c_void);
    }
    out
}

pub fn process_args(pid: u32) -> Option<Vec<String>> {
    if !alive(pid) {
        return None;
    }
    command_line(pid).map(|c| split_command_line(&c))
}

pub fn terminate(pid: u32, code: u32) -> bool {
    match open_process(pid, PROCESS_TERMINATE) {
        Some(h) => unsafe { TerminateProcess(h.0, code) != 0 },
        None => false,
    }
}

fn creation_time(pid: u32) -> Option<u64> {
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
    if unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) } == 0 {
        return None;
    }
    Some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
}

fn process_table() -> Vec<(u32, u32)> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return Vec::new();
    }
    let snap = Handle(snap);
    let mut out = Vec::new();
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snap.0, &mut e) } != 0 {
        loop {
            out.push((e.th32ProcessID, e.th32ParentProcessID));
            if unsafe { Process32NextW(snap.0, &mut e) } == 0 {
                break;
            }
        }
    }
    out
}

pub fn descendants(pid: u32) -> Vec<u32> {
    let table = process_table();
    let mut found = vec![pid];
    let mut born = vec![creation_time(pid)];
    let mut i = 0;
    while i < found.len() {
        let cur = found[i];
        let cur_born = born[i];
        for (p, pp) in &table {
            if *pp != cur || *p == cur || found.contains(p) {
                continue;
            }
            let t = creation_time(*p);
            let plausible = match (cur_born, t) {
                (Some(a), Some(b)) => b >= a,
                _ => false,
            };
            if plausible {
                found.push(*p);
                born.push(t);
            }
        }
        i += 1;
    }
    found.remove(0);
    found
}

pub fn kill_tree(pid: u32, code: u32) {
    if pid == 0 {
        return;
    }
    let mut all = descendants(pid);
    all.insert(0, pid);
    for p in all {
        terminate(p, code);
    }
}

pub struct Job(HANDLE);

unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new(kill_on_close: bool) -> io::Result<Job> {
        Job::with_limits(if kill_on_close {
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        } else {
            0
        })
    }

    pub fn new_supervisor() -> io::Result<Job> {
        Job::with_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)
    }

    fn with_limits(limits: u32) -> io::Result<Job> {
        let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Job(h);
        if limits != 0 {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = limits;
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(job)
    }

    pub fn assign_handle(&self, process: HANDLE) -> io::Result<()> {
        if unsafe { AssignProcessToJobObject(self.0, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn assign(&self, child: &Child) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        self.assign_handle(child.as_raw_handle() as HANDLE)
    }

    pub fn terminate(&self, code: u32) {
        unsafe {
            TerminateJobObject(self.0, code);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn pids(&self) -> Vec<u32> {
        let mut buf = vec![0usize; 2 + 1024];
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * std::mem::size_of::<usize>()) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        let n = (buf[0] & 0xffff_ffff).min(buf[1] & 0xffff_ffff).min(1024);
        buf[2..2 + n].iter().map(|p| *p as u32).collect()
    }
}

pub fn resume_process(pid: u32) {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap == INVALID_HANDLE_VALUE || snap.is_null() {
        return;
    }
    let snap = Handle(snap);
    let mut e: THREADENTRY32 = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    if unsafe { Thread32First(snap.0, &mut e) } == 0 {
        return;
    }
    loop {
        if e.th32OwnerProcessID == pid {
            let t = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, e.th32ThreadID) };
            if !t.is_null() {
                let t = Handle(t);
                unsafe {
                    ResumeThread(t.0);
                }
            }
        }
        if unsafe { Thread32Next(snap.0, &mut e) } == 0 {
            break;
        }
    }
}

pub fn spawn_in_job(cmd: &mut Command, job: &Job) -> io::Result<(Child, bool)> {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_SUSPENDED);
    let child = cmd.spawn()?;
    let assigned = job.assign(&child).is_ok();
    resume_process(child.id());
    Ok((child, assigned))
}

pub const SUSPENDED: u32 = CREATE_SUSPENDED;

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub fn spawn_detached(cmd: &mut Command) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
    match cmd.spawn() {
        Ok(c) => Ok(c),
        Err(_) => {
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
            cmd.spawn()
        }
    }
}

pub fn os_version() -> String {
    let mut v: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    v.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
    if unsafe { RtlGetVersion(&mut v) } < 0 {
        return format!("Windows {}", std::env::consts::ARCH);
    }
    format!(
        "Windows {}.{}.{} {}",
        v.dwMajorVersion,
        v.dwMinorVersion,
        v.dwBuildNumber,
        std::env::consts::ARCH
    )
}

fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    let mut len = 0u32;
    unsafe {
        GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len);
    }
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 8) as u32,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut s: *mut u16 = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut s) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let sid = unsafe { from_wide_ptr(s) };
    unsafe {
        LocalFree(s as *mut c_void);
    }
    Ok(sid)
}

pub fn restrict_to_owner(path: &Path) -> io::Result<()> {
    let sid = current_user_sid()?;
    let sddl = wide(&format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)"));
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let got = unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
    let result = if got == 0 || present == 0 {
        Err(io::Error::last_os_error())
    } else {
        let p = wide_path(path);
        let rc = unsafe {
            SetNamedSecurityInfoW(
                p.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null(),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(rc as i32))
        }
    };
    unsafe {
        LocalFree(sd);
    }
    result
}

type CtrlCallback = Box<dyn Fn() + Send + Sync>;

static ON_CLOSE: OnceLock<CtrlCallback> = OnceLock::new();

unsafe extern "system" fn ctrl_handler(kind: u32) -> windows_sys::core::BOOL {
    if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
        return 1;
    }
    if let Some(f) = ON_CLOSE.get() {
        f();
    }
    std::thread::sleep(std::time::Duration::from_secs(3));
    1
}

pub fn keep_running_on_interrupt(on_close: CtrlCallback) {
    let _ = ON_CLOSE.set(on_close);
    unsafe {
        SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }
}

pub fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for n in names {
            let p = dir.join(n);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub fn find_sh() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("NEBULA_SH").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(git) = find_in_path(&["git.exe"]) {
        for up in git.ancestors().skip(1).take(3) {
            roots.push(up.to_path_buf());
        }
    }
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(d) = std::env::var_os(var).filter(|d| !d.is_empty()) {
            roots.push(PathBuf::from(d).join("Git"));
        }
    }
    if let Some(d) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) {
        roots.push(PathBuf::from(d).join("Programs").join("Git"));
    }
    for root in &roots {
        let p = root.join("bin").join("sh.exe");
        if p.is_file() && root.join("usr").join("bin").join("sh.exe").is_file() {
            return Some(p);
        }
    }
    find_in_path(&["sh.exe"])
}

pub fn sh_path_arg(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub fn exit_when_parent_exits() {
    let me = std::process::id();
    let Some(ppid) = process_table()
        .into_iter()
        .find(|(p, _)| *p == me)
        .map(|(_, pp)| pp)
    else {
        return;
    };
    let Some(parent) = open_process(
        ppid,
        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
    ) else {
        return;
    };
    let mine = creation_time(me);
    let theirs = creation_time(ppid);
    if !matches!((theirs, mine), (Some(a), Some(b)) if a <= b) {
        return;
    }
    std::thread::spawn(move || {
        let parent = parent;
        unsafe {
            WaitForSingleObject(parent.0, INFINITE);
        }
        std::process::exit(0);
    });
}

pub fn terminate_matching(pred: impl Fn(&[String]) -> bool, code: u32) -> usize {
    let me = std::process::id();
    process_table()
        .into_iter()
        .filter(|(p, _)| *p != me)
        .filter(|(p, _)| process_args(*p).is_some_and(|a| pred(&a)))
        .filter(|(p, _)| terminate(*p, code))
        .count()
}
