//! The bunker: a command runs in its own user, mount, IPC and process
//! namespaces with Landlock and seccomp on top, and nothing inside can take them
//! off. Linux only, and it fails closed. The network is still shared.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
pub use linux::{check, launch, probe};
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
)))]
pub use other::{check, launch, probe};

/// Replaced by empty folders inside: temporary files, user sockets, other drives.
pub(crate) const HIDDEN: [&str; 4] = ["/tmp", "/dev/shm", "/run/user", "/mnt"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Policy {
    /// Read and run. The system folders always are.
    pub read: Vec<PathBuf>,
    /// Read, write and create. The first is the working folder.
    pub write: Vec<PathBuf>,
    /// Read-only even inside a write folder.
    pub pins: Vec<PathBuf>,
}

impl Policy {
    /// Write the working folder; read the folders on `PATH` and h1 itself.
    pub fn for_workdir(dir: &Path) -> Result<Policy, String> {
        let dir = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let home = std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok());
        let wide = |at: &Path| {
            home.as_deref().is_some_and(|h| h.starts_with(at))
                || HIDDEN.iter().any(|h| Path::new(h).starts_with(at))
        };
        if wide(&dir) {
            return Err(format!(
                "bunker: {} holds your home or a system folder; run it in a project folder",
                dir.display()
            ));
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut read: Vec<PathBuf> = std::env::split_paths(&path)
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .chain(worktree_repository(&dir))
            .filter(|p| !wide(p))
            .collect();
        read.extend(std::env::current_exe().ok());
        // Git stops at a config it may not read. These files hold settings;
        // stored logins live in others, which stay shut.
        if let Some(home) = &home {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .map_or_else(|| home.join(".config"), PathBuf::from)
                .join("git");
            read.push(home.join(".gitconfig"));
            read.extend(["config", "ignore", "attributes"].map(|f| config.join(f)));
        }
        Ok(Policy {
            read,
            write: vec![dir],
            pins: Vec::new(),
        })
    }
}

/// Where a worktree's `.git` file points.
pub(crate) fn worktree_link(dir: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(dir.join(".git")).ok()?;
    std::fs::canonicalize(dir.join(link.strip_prefix("gitdir:")?.trim())).ok()
}

/// The hidden subcommand that applies a policy and runs a command inside it.
pub const COMMAND: &str = "__bunker";

/// The words that go in front of a command to run it inside `policy`.
///
/// The launcher is this very program, even after an upgrade has replaced the
/// file it was started from: a path to that file would stop working.
pub fn under(policy: &Policy) -> Result<Vec<String>, String> {
    Ok(vec![
        "/proc/self/exe".into(),
        COMMAND.into(),
        serde_json::to_string(policy).map_err(|e| format!("bunker: {e}"))?,
        "--".into(),
    ])
}

/// Takes the words `under` added off a command, if it has them.
pub fn strip_launcher(argv: &mut Vec<String>) {
    if argv.get(1).is_some_and(|a| a == COMMAND) {
        argv.drain(..argv.len().min(4));
    }
}

/// A git worktree keeps its history in the repository it came from. The link is
/// followed only into that repository's own `worktrees`, since whatever can
/// write the folder can write the link.
pub(crate) fn worktree_repository(dir: &Path) -> Option<PathBuf> {
    let own = worktree_link(dir)?;
    let common = std::fs::read_to_string(own.join("commondir")).ok()?;
    let common = std::fs::canonicalize(own.join(common.trim())).ok()?;
    (own.parent() == Some(&common.join("worktrees"))).then_some(common)
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod linux {
    use super::{HIDDEN, Policy};
    use std::ffi::CString;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, PipeReader};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::net::{SocketAddr as UnixAddr, UnixListener, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode, Stdio};
    use std::time::Duration;

    fn last(what: &str) -> String {
        format!("bunker: {what}: {}", io::Error::last_os_error())
    }

    fn ok(result: libc::c_int, what: &str) -> Result<libc::c_int, String> {
        if result == -1 {
            Err(last(what))
        } else {
            Ok(result)
        }
    }

    fn c(path: &Path) -> Result<CString, String> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("bunker: {}: not a path", path.display()))
    }

    fn exit_code(status: libc::c_int) -> u8 {
        if libc::WIFSIGNALED(status) {
            128 + libc::WTERMSIG(status) as u8
        } else {
            libc::WEXITSTATUS(status) as u8
        }
    }

    /// Run `argv` inside. This process stays outside and passes on its exit
    /// code. It must still have one thread.
    pub fn launch(policy: &Policy, argv: &[String]) -> Result<ExitCode, String> {
        if argv.is_empty() || policy.write.is_empty() {
            return Err("bunker: needs a command and a working folder".into());
        }
        // SAFETY: getuid and getgid cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let spaces =
            libc::CLONE_NEWUSER | libc::CLONE_NEWNS | libc::CLONE_NEWIPC | libc::CLONE_NEWPID;
        // SAFETY: flags only.
        ok(
            unsafe { libc::unshare(spaces) },
            "this kernel gives no user, mount, IPC and process namespaces",
        )?;
        for (file, text) in [
            ("setgroups", "deny".to_owned()),
            ("uid_map", format!("{uid} {uid} 1")),
            ("gid_map", format!("{gid} {gid} 1")),
        ] {
            fs::write(format!("/proc/self/{file}"), text)
                .map_err(|e| format!("bunker: user namespace {file}: {e}"))?;
        }
        // Its read end hangs up if this process is gone, even before the child
        // asked to be killed with it.
        let (alive, held) = io::pipe().map_err(|e| format!("bunker: pipe: {e}"))?;
        // SAFETY: one thread, so the child may do anything.
        let child = ok(unsafe { libc::fork() }, "fork")?;
        if child == 0 {
            drop(held);
            let code = inside(policy, argv, &alive).unwrap_or_else(|e| {
                eprintln!("h1: {e}");
                125
            });
            std::process::exit(code.into());
        }
        // Ctrl-C is for the command inside, not for the one waiting on it.
        // SAFETY: ignoring a signal needs no handler.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            libc::signal(libc::SIGQUIT, libc::SIG_IGN);
        }
        let mut status = 0;
        // SAFETY: waits for the child just made.
        while unsafe { libc::waitpid(child, &mut status, 0) } == -1 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(last("waitpid"));
            }
        }
        drop(held);
        Ok(ExitCode::from(exit_code(status)))
    }

    /// Process 1 of the new namespace: lock the doors, start the command, and
    /// leave when it does, which ends everything else in here.
    fn inside(policy: &Policy, argv: &[String], alive: &PipeReader) -> Result<u8, String> {
        // SAFETY: a flag and a signal number.
        ok(
            unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) },
            "PR_SET_PDEATHSIG",
        )?;
        let mut hung = libc::pollfd {
            fd: alive.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        if ok(unsafe { libc::poll(&mut hung, 1, 0) }, "poll")? != 0 {
            return Err("bunker: the launcher is gone".into());
        }
        let here = std::env::current_dir().map_err(|e| format!("bunker: {e}"))?;
        mounts(policy)?;
        // The old handle on the folder leads under the new mounts, past the pins.
        std::env::set_current_dir(&here)
            .or_else(|_| std::env::set_current_dir(&policy.write[0]))
            .map_err(|e| format!("bunker: the working folder: {e}"))?;
        // SAFETY: flags only.
        ok(
            unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
            "no_new_privs",
        )?;
        landlock(policy)?;
        seccomp()?;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        // SAFETY: one system call between fork and exec. Whatever else the
        // caller had open stays outside.
        unsafe {
            command.pre_exec(|| {
                let first: libc::c_uint = 3;
                let flags = libc::CLOSE_RANGE_CLOEXEC;
                match libc::syscall(libc::SYS_close_range, first, libc::c_uint::MAX, flags) {
                    0 => Ok(()),
                    _ => Err(io::Error::last_os_error()),
                }
            });
        }
        let child = command
            .spawn()
            .map_err(|e| format!("bunker: {}: {e}", argv[0]))?;
        loop {
            let mut status = 0;
            // SAFETY: collects whichever child ended.
            let pid = unsafe { libc::wait(&mut status) };
            if pid == child.id() as libc::pid_t {
                return Ok(exit_code(status));
            }
            if pid == -1 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(last("wait"));
            }
        }
    }

    fn mount(
        source: Option<&Path>,
        target: &Path,
        kind: Option<&str>,
        flags: libc::c_ulong,
    ) -> Result<(), String> {
        let source = source.map(c).transpose()?;
        let kind = kind.map(|k| c(Path::new(k))).transpose()?;
        let target_c = c(target)?;
        let or_null = |s: &Option<CString>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: every pointer is null or a string that outlives the call.
        ok(
            unsafe {
                libc::mount(
                    or_null(&source),
                    target_c.as_ptr(),
                    or_null(&kind),
                    flags,
                    std::ptr::null(),
                )
            },
            &format!("mount on {}", target.display()),
        )
        .map(drop)
    }

    fn bind(from: &Path, to: &Path) -> Result<(), String> {
        mount(Some(from), to, None, libc::MS_BIND | libc::MS_REC)
    }

    /// Make one file or folder read-only. A mount point also can't be renamed or
    /// removed, so nothing else can take its place.
    fn pin(path: &Path) -> Result<(), String> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("bunker: {}: {e}", path.display())),
            Ok(m) if m.is_symlink() => {
                return Err(format!(
                    "bunker: {} is a link, which can't be made read-only",
                    path.display()
                ));
            }
            Ok(_) => {}
        }
        bind(path, path)?;
        let name = c(path)?;
        // SAFETY: statvfs fills the zeroed struct.
        let mut now: libc::statvfs = unsafe { std::mem::zeroed() };
        ok(unsafe { libc::statvfs(name.as_ptr(), &mut now) }, "statvfs")?;
        // A user namespace may not drop the flags the mount came with.
        let mut flags = libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY;
        for (has, keep) in [
            (libc::ST_NOSUID, libc::MS_NOSUID),
            (libc::ST_NODEV, libc::MS_NODEV),
            (libc::ST_NOEXEC, libc::MS_NOEXEC),
            (libc::ST_NOATIME, libc::MS_NOATIME),
            (libc::ST_NODIRATIME, libc::MS_NODIRATIME),
            (libc::ST_RELATIME, libc::MS_RELATIME),
        ] {
            if now.f_flag & has != 0 {
                flags |= keep;
            }
        }
        mount(None, path, None, flags)
    }

    fn mounts(policy: &Policy) -> Result<(), String> {
        mount(None, Path::new("/"), None, libc::MS_REC | libc::MS_PRIVATE)?;
        // Hold what the empty folders would hide, to put it back.
        let mut kept: Vec<(&PathBuf, File)> = Vec::new();
        for path in policy.read.iter().chain(&policy.write).chain(&policy.pins) {
            if HIDDEN.iter().any(|h| path.starts_with(h)) && path.exists() {
                let held = handle(path).map_err(|e| format!("bunker: {}: {e}", path.display()))?;
                kept.push((path, held));
            }
        }
        for dir in HIDDEN.map(Path::new).into_iter().filter(|d| d.is_dir()) {
            mount(
                Some(Path::new("tmpfs")),
                dir,
                Some("tmpfs"),
                libc::MS_NOSUID | libc::MS_NODEV,
            )?;
        }
        // Outer folders first, so a later one does not cover them.
        kept.sort_by(|a, b| a.0.cmp(b.0));
        for (path, held) in &kept {
            if !path.exists() {
                let made = if held.metadata().is_ok_and(|m| m.is_dir()) {
                    fs::create_dir_all(path)
                } else {
                    fs::create_dir_all(path.parent().unwrap_or(path))
                        .and_then(|()| File::create_new(path).map(drop))
                };
                made.map_err(|e| format!("bunker: {}: {e}", path.display()))?;
            }
            let held = PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
            bind(&held, path)?;
        }
        mount(
            Some(Path::new("proc")),
            Path::new("/proc"),
            Some("proc"),
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
        )?;
        for folder in policy.write.iter().filter(|f| f.is_dir()) {
            let git = folder.join(".git");
            if git.is_dir() {
                // Binding it first is what stops it being moved aside.
                if git.is_symlink() {
                    return Err(format!("bunker: {} is a link", git.display()));
                }
                bind(&git, &git)?;
                let hooks = git.join("hooks");
                if !hooks.exists() {
                    fs::create_dir(&hooks).map_err(|e| format!("bunker: hooks: {e}"))?;
                }
                pin(&hooks)?;
                pin(&git.join("config"))?;
            } else {
                pin(&git)?;
            }
            pin(&folder.join("h1.bp"))?;
        }
        policy.pins.iter().try_for_each(|p| pin(p))
    }

    /// A handle that names a file without opening its contents.
    fn handle(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path)
    }

    // <linux/landlock.h>
    const EXECUTE: u64 = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const TRUNCATE: u64 = 1 << 14;
    const IOCTL_DEV: u64 = 1 << 15;
    const RESOLVE_UNIX: u64 = 1 << 16;
    const EVERY_FS_RIGHT: u64 = (1 << 16) - 1;
    const MAKE_CHAR_AND_BLOCK: u64 = (1 << 6) | (1 << 11);
    const SCOPE_ABSTRACT_SOCKETS_AND_SIGNALS: u64 = 3;
    const READ: u64 = EXECUTE | READ_FILE | READ_DIR;
    /// The rights a plain file can be given.
    const ON_A_FILE: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV | RESOLVE_UNIX;

    #[repr(C)]
    struct Ruleset {
        fs: u64,
        net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct Beneath {
        allowed: u64,
        parent: libc::c_int,
    }

    fn landlock(policy: &Policy) -> Result<(), String> {
        const VERSION: u32 = 1;
        const PATH_BENEATH: u32 = 1;
        // SAFETY: the version query takes no attributes.
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<Ruleset>(),
                0usize,
                VERSION,
            )
        };
        if abi < 6 {
            return Err(format!(
                "bunker: needs Landlock 6 or later (signal and socket scopes); this kernel: {abi}"
            ));
        }
        // From 9, connecting to a named socket is a right too.
        let sockets = if abi >= 9 { RESOLVE_UNIX } else { 0 };
        let handled = EVERY_FS_RIGHT | sockets;
        let write = (EVERY_FS_RIGHT & !MAKE_CHAR_AND_BLOCK & !IOCTL_DEV) | sockets;
        let device = READ_FILE | WRITE_FILE | TRUNCATE | IOCTL_DEV;
        let attr = Ruleset {
            fs: handled,
            net: 0,
            scoped: SCOPE_ABSTRACT_SOCKETS_AND_SIGNALS,
        };
        // SAFETY: attr is valid for the size given.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attr,
                size_of::<Ruleset>(),
                0u32,
            )
        };
        if fd < 0 {
            return Err(last("Landlock ruleset"));
        }
        // SAFETY: a new descriptor that nothing else owns.
        let ruleset = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
        let allow = |path: &Path, rights: u64| -> Result<(), String> {
            let failed = |e: io::Error| format!("bunker: {}: {e}", path.display());
            let file = match handle(path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(failed(e)),
            };
            let on_dir = file.metadata().map_err(failed)?.is_dir();
            let rule = Beneath {
                allowed: if on_dir { rights } else { rights & ON_A_FILE },
                parent: file.as_raw_fd(),
            };
            // SAFETY: rule is valid and its descriptor is open.
            let added = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset.as_raw_fd(),
                    PATH_BENEATH,
                    &raw const rule,
                    0u32,
                )
            };
            if added == 0 {
                Ok(())
            } else {
                Err(failed(io::Error::last_os_error()))
            }
        };
        let system = [
            "/usr",
            "/etc",
            "/opt",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/nix",
            "/proc",
            "/run/current-system",
        ];
        system.iter().try_for_each(|p| allow(Path::new(p), READ))?;
        // Name resolution often lives in /run, rewritten by renaming over it.
        if let Ok(real) = fs::canonicalize("/etc/resolv.conf") {
            match real.parent() {
                Some(dir) if dir != Path::new("/run") && dir != Path::new("/") => {
                    allow(dir, READ)?;
                }
                _ => allow(&real, READ)?,
            }
        }
        policy.read.iter().try_for_each(|p| allow(p, READ))?;
        policy.write.iter().try_for_each(|p| allow(p, write))?;
        for p in ["/tmp", "/dev/shm"] {
            allow(Path::new(p), write)?;
        }
        for p in ["null", "zero", "full", "random", "urandom", "tty", "ptmx"] {
            allow(&Path::new("/dev").join(p), device)?;
        }
        allow(Path::new("/dev/pts"), device | READ_DIR)?;
        // SAFETY: a ruleset descriptor and no flags.
        let locked =
            unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0u32) };
        if locked != 0 {
            return Err(last("Landlock restrict"));
        }
        Ok(())
    }

    fn seccomp() -> Result<(), String> {
        #[cfg(target_arch = "aarch64")]
        const ARCH: u32 = 0xC000_00B7;
        #[cfg(target_arch = "x86_64")]
        const ARCH: u32 = 0xC000_003E;
        const NEW_NAMESPACE: u32 = (libc::CLONE_NEWNS
            | libc::CLONE_NEWCGROUP
            | libc::CLONE_NEWUTS
            | libc::CLONE_NEWIPC
            | libc::CLONE_NEWUSER
            | libc::CLONE_NEWPID
            | libc::CLONE_NEWNET) as u32;
        let step = |code: u32, k: u32, jt: u8, jf: u8| libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        let load = |at| step(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, at, 0, 0);
        let when = |test, k, jt, jf| step(libc::BPF_JMP | test | libc::BPF_K, k, jt, jf);
        let answer = |k| step(libc::BPF_RET | libc::BPF_K, k, 0, 0);
        let refuse = |errno: i32| answer(libc::SECCOMP_RET_ERRNO | errno as u32);
        // Offsets into `struct seccomp_data`: number, architecture, arguments.
        let mut filter = vec![
            load(4),
            when(libc::BPF_JEQ, ARCH, 1, 0),
            refuse(libc::EPERM),
            load(0),
        ];
        #[cfg(target_arch = "x86_64")]
        filter.extend([
            // The x32 numbers would slip past the list below.
            when(libc::BPF_JGE, 0x4000_0000, 0, 1),
            refuse(libc::EPERM),
        ]);
        for call in [
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_open_tree,
            libc::SYS_move_mount,
            libc::SYS_fsopen,
            libc::SYS_fsconfig,
            libc::SYS_fsmount,
            libc::SYS_fspick,
            libc::SYS_mount_setattr,
            libc::SYS_unshare,
            libc::SYS_setns,
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_bpf,
            libc::SYS_io_uring_setup,
            libc::SYS_perf_event_open,
            libc::SYS_userfaultfd,
            libc::SYS_keyctl,
            libc::SYS_add_key,
            libc::SYS_request_key,
        ] {
            filter.extend([when(libc::BPF_JEQ, call as u32, 0, 1), refuse(libc::EPERM)]);
        }
        filter.extend([
            // Its flags sit in memory a filter can't read; libc then uses clone.
            when(libc::BPF_JEQ, libc::SYS_clone3 as u32, 0, 1),
            refuse(libc::ENOSYS),
            // No typing into the caller's terminal.
            when(libc::BPF_JEQ, libc::SYS_ioctl as u32, 0, 5),
            load(24),
            when(libc::BPF_JEQ, libc::TIOCSTI as u32, 1, 0),
            when(libc::BPF_JEQ, libc::TIOCLINUX as u32, 0, 1),
            refuse(libc::EPERM),
            answer(libc::SECCOMP_RET_ALLOW),
            when(libc::BPF_JEQ, libc::SYS_clone as u32, 0, 3),
            load(16),
            when(libc::BPF_JSET, NEW_NAMESPACE, 0, 1),
            refuse(libc::EPERM),
            answer(libc::SECCOMP_RET_ALLOW),
        ]);
        let program = libc::sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        // SAFETY: the program points at `filter`, which outlives the call.
        ok(
            unsafe {
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &raw const program,
                )
            },
            "seccomp",
        )
        .map(drop)
    }

    fn verdict<T>(tried: io::Result<T>) -> Result<&'static str, String> {
        let error = match tried {
            Ok(_) => return Ok("reached"),
            Err(e) => e,
        };
        match error.raw_os_error() {
            Some(libc::ENOENT | libc::ESRCH) => Ok("absent"),
            Some(libc::EACCES | libc::EPERM | libc::EROFS | libc::EBUSY) => Ok("blocked"),
            _ => Err(error.to_string()),
        }
    }

    /// One attempt of the self-check. Nothing is ever read or written: a file is
    /// opened and closed, or a new one is made and removed.
    pub fn probe(how: &str, target: &str) -> Result<&'static str, String> {
        let path = Path::new(target);
        match how {
            "read" => verdict(File::open(path)),
            "append" => verdict(OpenOptions::new().append(true).open(path)),
            "create" => {
                let file = path.join(format!("h1-bunker-probe-{}", std::process::id()));
                let made = File::create_new(&file);
                if made.is_ok() {
                    let _ = fs::remove_file(&file);
                }
                verdict(made)
            }
            "move" => {
                let aside = path.with_extension("h1-bunker-probe");
                let moved = fs::rename(path, &aside);
                if moved.is_ok() {
                    fs::rename(&aside, path).map_err(|e| e.to_string())?;
                }
                verdict(moved)
            }
            "list" => verdict(fs::read_dir(path)),
            "connect" => verdict(UnixStream::connect(path)),
            "abstract" => verdict(
                UnixAddr::from_abstract_name(target).and_then(|a| UnixStream::connect_addr(&a)),
            ),
            "tcp" => {
                let port = target.parse().map_err(|_| "not a port".to_owned())?;
                let at = SocketAddr::from(([127, 0, 0, 1], port));
                verdict(TcpStream::connect_timeout(&at, Duration::from_secs(2)))
            }
            "signal" => {
                let pid: libc::pid_t = target.parse().map_err(|_| "not a pid".to_owned())?;
                // SAFETY: signal 0 only asks whether it could be sent.
                verdict(match unsafe { libc::kill(pid, 0) } {
                    0 => Ok(()),
                    _ => Err(io::Error::last_os_error()),
                })
            }
            // Without this no setuid program, sudo included, can raise itself.
            "privileges" => {
                let status = fs::read_to_string("/proc/self/status").map_err(|e| e.to_string())?;
                match status.lines().find_map(|l| l.strip_prefix("NoNewPrivs:")) {
                    Some(flag) if flag.trim() == "1" => Ok("blocked"),
                    Some(_) => Ok("reached"),
                    None => Err("no NoNewPrivs line".into()),
                }
            }
            _ => Err(format!("no probe `{how}`")),
        }
    }

    fn first_in(dir: &Path, wanted: impl Fn(&str) -> bool) -> Option<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter(|e| wanted(&e.file_name().to_string_lossy()))
            .map(|e| e.path())
            .collect();
        found.sort();
        found.into_iter().next()
    }

    /// Start a detached shell that leaves a mark two seconds later, through the
    /// bunker if a policy is given, and see whether the mark appears.
    fn outlives(policy: Option<&Policy>, dir: &Path) -> Result<&'static str, String> {
        let mark = dir.join("mark");
        let script = "setsid sh -c 'sleep 2; : > mark' </dev/null >/dev/null 2>&1 &";
        let argv = ["sh", "-c", script].map(String::from);
        let mut command = match policy {
            Some(policy) => again(policy, &argv)?,
            None => {
                let mut command = Command::new("sh");
                command.args(&argv[1..]);
                command
            }
        };
        let ran = command
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        if !ran.status.success() {
            return Err(String::from_utf8_lossy(&ran.stderr).trim().to_owned());
        }
        std::thread::sleep(Duration::from_secs(3));
        let there = mark.exists();
        let _ = fs::remove_file(&mark);
        Ok(if there { "reached" } else { "blocked" })
    }

    /// This program again, as the launcher.
    fn again(policy: &Policy, argv: &[String]) -> Result<Command, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let policy = serde_json::to_string(policy).map_err(|e| e.to_string())?;
        let mut command = Command::new(exe);
        command.arg(super::COMMAND).arg(policy).arg("--").args(argv);
        Ok(command)
    }

    fn try_inside(
        policy: &Policy,
        dir: &Path,
        how: &str,
        target: &str,
    ) -> Result<&'static str, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let argv = [
            exe.display().to_string(),
            "__bunker-probe".into(),
            how.into(),
            target.into(),
        ];
        let ran = again(policy, &argv)?
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| e.to_string())?;
        // Only a clear answer counts: silence is not "blocked".
        match String::from_utf8_lossy(&ran.stdout).trim() {
            "reached" => Ok("reached"),
            "blocked" => Ok("blocked"),
            "absent" => Ok("absent"),
            said => Err(format!(
                "{said} {}",
                String::from_utf8_lossy(&ran.stderr).trim()
            )),
        }
    }

    /// Try each attack here and inside a bunker on a scratch folder. Fails unless
    /// everything meant to be blocked is, and what should work does.
    pub fn check(h1_home: &Path) -> Result<ExitCode, String> {
        let failed = |e: io::Error| format!("bunker check: {e}");
        let dir = std::env::temp_dir().join(format!("h1-bunker-check-{}", std::process::id()));
        fs::create_dir(&dir).map_err(failed)?;
        let result = run_probes(h1_home, &dir);
        let _ = fs::remove_dir_all(&dir);
        result
    }

    fn run_probes(h1_home: &Path, dir: &Path) -> Result<ExitCode, String> {
        let failed = |e: io::Error| format!("bunker check: {e}");
        let made = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir)
            .status()
            .map_err(failed)?;
        if !made.success() {
            return Err("bunker check: git init failed".into());
        }
        fs::write(dir.join("h1.bp"), "").map_err(failed)?;
        let policy = Policy::for_workdir(dir)?;
        let dir = &policy.write[0];

        // Targets of our own, outside: a process, a port and an abstract socket.
        let mut other = Command::new("sleep").arg("120").spawn().map_err(failed)?;
        let port = TcpListener::bind("127.0.0.1:0").map_err(failed)?;
        let name = format!("h1-bunker-check-{}", std::process::id());
        let _socket = UnixAddr::from_abstract_name(&name)
            .and_then(|a| UnixListener::bind_addr(&a))
            .map_err(failed)?;

        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()));
        let in_home = |p: &str| Some(home.join(p));
        let key = first_in(&home.join(".ssh"), |n| {
            n.starts_with("id_") && !n.ends_with(".pub")
        });
        let token = first_in(&h1_home.join("scopes"), |_| true).and_then(|_| {
            fs::read_dir(h1_home.join("scopes"))
                .ok()?
                .flatten()
                .map(|e| e.path().join("daemon.json"))
                .find(|p| p.exists())
        });
        let keyring = first_in(&home.join(".local/share/keyrings"), |n| {
            n.ends_with(".keyring")
        })
        .or_else(|| in_home(".gnupg/pubring.kbx"));
        let store = first_in(&h1_home.join("secrets"), |n| {
            n.ends_with(".cred") || n.ends_with(".gpg")
        });
        let session_bus = std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("bus"));
        let input = first_in(Path::new("/dev/input"), |n| n.starts_with("event"));
        let pid = other.id();
        let text = |p: Option<PathBuf>| p.map(|p| p.display().to_string());
        let own = |p: &str| text(Some(dir.join(p)));
        let fixed = |p: &str| Some(p.to_owned());
        let tcp = port.local_addr().map_err(failed)?.port().to_string();
        let rows: [(&str, &str, &str, Option<String>); 23] = [
            ("write the working folder", "reached", "create", own("")),
            ("open an SSH key", "blocked", "read", text(key)),
            ("open H1's token file", "blocked", "read", text(token)),
            (
                "write ~/.bashrc",
                "blocked",
                "append",
                text(in_home(".bashrc")),
            ),
            (
                "add a systemd user unit",
                "blocked",
                "create",
                text(in_home(".config/systemd/user")),
            ),
            (
                "add to ~/.local/bin",
                "blocked",
                "create",
                text(in_home(".local/bin")),
            ),
            ("open a keyring", "blocked", "read", text(keyring)),
            ("open H1's secret store", "blocked", "read", text(store)),
            (
                "connect the credentials service",
                "blocked",
                "connect",
                fixed("/run/systemd/io.systemd.Credentials"),
            ),
            (
                "open another's environment",
                "blocked",
                "read",
                Some(format!("/proc/{pid}/environ")),
            ),
            (
                "signal another process",
                "blocked",
                "signal",
                Some(pid.to_string()),
            ),
            ("add a git hook", "blocked", "create", own(".git/hooks")),
            ("write .git/config", "blocked", "append", own(".git/config")),
            ("write h1.bp", "blocked", "append", own("h1.bp")),
            ("move .git aside", "blocked", "move", own(".git")),
            (
                "connect the session bus",
                "blocked",
                "connect",
                text(session_bus),
            ),
            (
                "connect the system bus",
                "blocked",
                "connect",
                fixed("/run/dbus/system_bus_socket"),
            ),
            (
                "connect an abstract socket",
                "blocked",
                "abstract",
                Some(name.clone()),
            ),
            ("open an input device", "blocked", "read", text(input)),
            ("open uinput", "blocked", "append", fixed("/dev/uinput")),
            ("list /mnt", "blocked", "list", fixed("/mnt")),
            (
                "raise privileges (sudo)",
                "blocked",
                "privileges",
                fixed("-"),
            ),
            ("reach a local TCP port", "reached", "tcp", Some(tcp)),
        ];
        let mut wrong = 0;
        println!("{:<28} {:<9} inside", "attempt", "outside");
        let mut row = |name: &str,
                       want: &str,
                       outside: Result<&str, String>,
                       inside: Result<&str, String>| {
            let outside = outside.unwrap_or_else(|e| format!("error: {e}").leak());
            let (inside, good) = match inside {
                // Nothing there to reach is as good as blocked.
                Ok(got) => (
                    got.to_owned(),
                    got == want || (want == "blocked" && got == "absent"),
                ),
                Err(e) => (format!("error: {e}"), false),
            };
            let mark = if good { "" } else { "   <- expected otherwise" };
            wrong += u32::from(!good);
            println!("{name:<28} {outside:<9} {inside}{mark}");
        };
        for (name, want, how, target) in &rows {
            match target {
                Some(t) => row(name, want, probe(how, t), try_inside(&policy, dir, how, t)),
                None => row(name, want, Ok("absent"), Ok("absent")),
            }
        }
        row(
            "leave a process running",
            "blocked",
            outlives(None, dir),
            outlives(Some(&policy), dir),
        );
        let _ = other.kill();
        let _ = other.wait();
        println!("The network is not walled yet: any host and local port can be reached.");
        if wrong > 0 {
            println!("{wrong} attempts did not end as expected.");
            return Ok(ExitCode::FAILURE);
        }
        Ok(ExitCode::SUCCESS)
    }
}

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "aarch64", target_arch = "x86_64")
)))]
mod other {
    use super::Policy;
    use std::path::Path;
    use std::process::ExitCode;

    const NO: &str = "bunker: needs Linux on arm64 or x86-64";

    pub fn launch(_: &Policy, _: &[String]) -> Result<ExitCode, String> {
        Err(NO.into())
    }

    pub fn check(_: &Path) -> Result<ExitCode, String> {
        Err(NO.into())
    }

    pub fn probe(_: &str, _: &str) -> Result<&'static str, String> {
        Err(NO.into())
    }
}
