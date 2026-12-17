//! macOS stand-ins for what Linux gets from `/proc` and `PR_SET_PDEATHSIG`:
//! the process table and command lines (libproc, `sysctl`), identity
//! (`uname`, `ttyname`, `getpwuid`), and a kqueue watcher that stops
//! cloudflared when the daemon dies.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;

/// `p_stat` of a zombie (`SZOMB` in `<sys/proc.h>`).
const SZOMB: u32 = 5;

fn bsdinfo(pid: u32) -> Option<libc::proc_bsdinfo> {
    let pid = c_int::try_from(pid).ok().filter(|p| *p > 0)?;
    let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut _ as *mut c_void,
            size,
        )
    };
    (n == size).then_some(info)
}

/// Whether `pid` exists and is not a zombie.
pub fn alive(pid: u32) -> bool {
    bsdinfo(pid).is_some_and(|i| i.pbi_status != SZOMB)
}

fn all_pids() -> Vec<u32> {
    let n = unsafe { libc::proc_listallpids(null_mut(), 0) };
    if n <= 0 {
        return Vec::new();
    }
    // Room for processes started between the two calls.
    let cap = n as usize + 64;
    let mut buf = vec![0 as c_int; cap];
    let got = unsafe {
        libc::proc_listallpids(
            buf.as_mut_ptr() as *mut c_void,
            (cap * size_of::<c_int>()) as c_int,
        )
    };
    if got <= 0 {
        return Vec::new();
    }
    buf.truncate((got as usize).min(cap));
    buf.into_iter()
        .filter(|p| *p > 0)
        .map(|p| p as u32)
        .collect()
}

/// (pid, parent pid) of every process this user may inspect.
pub fn parent_table() -> Vec<(u32, u32)> {
    all_pids()
        .into_iter()
        .filter_map(|p| bsdinfo(p).map(|i| (p, i.pbi_ppid)))
        .collect()
}

/// The argument vector of a live process (`/proc/<pid>/cmdline` on Linux).
/// `None` for a process that is gone, a zombie, or another user's.
pub fn process_args(pid: u32) -> Option<Vec<Vec<u8>>> {
    let pid = c_int::try_from(pid).ok().filter(|p| *p > 0)?;
    let mut argmax: c_int = 0;
    let mut size = size_of::<c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            &mut argmax as *mut _ as *mut c_void,
            &mut size,
            null_mut(),
            0,
        )
    };
    if rc != 0 || argmax <= 0 {
        return None;
    }
    let mut buf = vec![0u8; argmax as usize];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
            null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    parse_procargs2(&buf[..size.min(buf.len())])
}

/// KERN_PROCARGS2 layout: `int argc`, the executable path, NUL padding,
/// then argc NUL-terminated arguments (followed by the environment).
fn parse_procargs2(buf: &[u8]) -> Option<Vec<Vec<u8>>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    let mut rest = &buf[4..];
    let end = rest.iter().position(|b| *b == 0)?;
    rest = &rest[end..];
    let start = rest.iter().position(|b| *b != 0)?;
    rest = &rest[start..];
    let mut args = Vec::new();
    for _ in 0..argc.max(0) {
        if rest.is_empty() {
            break;
        }
        let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
        args.push(rest[..end].to_vec());
        rest = &rest[(end + 1).min(rest.len())..];
    }
    Some(args)
}

fn field(f: &[c_char]) -> String {
    unsafe { CStr::from_ptr(f.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_string()
}

/// (sysname, nodename, release, machine), like `uname -snrm`.
pub fn uname() -> Option<(String, String, String, String)> {
    let mut u: libc::utsname = unsafe { zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return None;
    }
    Some((
        field(&u.sysname),
        field(&u.nodename),
        field(&u.release),
        field(&u.machine),
    ))
}

/// The terminal device on file descriptor `fd` (`/dev/ttys003`).
pub fn ttyname(fd: c_int) -> Option<String> {
    let mut buf = [0 as c_char; 128];
    if unsafe { libc::ttyname_r(fd, buf.as_mut_ptr(), buf.len()) } != 0 {
        return None;
    }
    Some(field(&buf)).filter(|s| !s.is_empty())
}

/// The login name of `uid` from the directory service (macOS keeps normal
/// users out of /etc/passwd).
pub fn user_name(uid: u32) -> Option<String> {
    let mut pw: libc::passwd = unsafe { zeroed() };
    let mut buf = vec![0 as c_char; 4096];
    let mut out: *mut libc::passwd = null_mut();
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc != 0 || out.is_null() || pw.pw_name.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(pw.pw_name) }.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
}

fn proc_event(pid: u32, flags: u16) -> libc::kevent {
    libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: null_mut(),
    }
}

/// Register an exit watch on `pid`; false when it has already exited.
fn watch_exit(kq: c_int, pid: u32) -> bool {
    let ev = proc_event(pid, libc::EV_ADD | libc::EV_ONESHOT);
    let rc = unsafe { libc::kevent(kq, &ev, 1, null_mut(), 0, std::ptr::null()) };
    rc == 0
}

/// `nebula tunnel-watch <daemon> <cloudflared> --run`: what Linux does with
/// `PR_SET_PDEATHSIG`. Wait until either process exits; if the daemon goes
/// first, send cloudflared SIGTERM. Both pids are registered with kqueue
/// while alive, so a recycled pid can never be signalled: cloudflared's own
/// exit is always noticed before its pid could be reused.
pub fn watch_and_stop(daemon: u32, cloudflared: u32) -> i32 {
    let kq = unsafe { libc::kqueue() };
    if kq < 0 {
        eprintln!(
            "nebula: warning: kqueue failed ({}), cloudflared is not tied to the daemon",
            std::io::Error::last_os_error()
        );
        return 1;
    }
    if !watch_exit(kq, cloudflared) {
        return 0;
    }
    let daemon_gone = !watch_exit(kq, daemon);
    if !daemon_gone {
        let mut out: libc::kevent = unsafe { zeroed() };
        loop {
            let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut out, 1, std::ptr::null()) };
            if n == 1 {
                break;
            }
            if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return 1;
            }
        }
        if out.ident == cloudflared as libc::uintptr_t {
            return 0;
        }
        // The daemon is gone; make sure cloudflared did not exit at the same time.
        let mut more: libc::kevent = unsafe { zeroed() };
        let zero = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let n = unsafe { libc::kevent(kq, std::ptr::null(), 0, &mut more, 1, &zero) };
        if n == 1 && more.ident == cloudflared as libc::uintptr_t {
            return 0;
        }
    }
    if let Some(p) = rustix::process::Pid::from_raw(cloudflared as i32) {
        let _ = rustix::process::kill_process(p, rustix::process::Signal::TERM);
    }
    0
}

