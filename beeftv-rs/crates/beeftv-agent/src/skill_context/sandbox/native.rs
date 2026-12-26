//! 只为已批准的单文件技能启动受限系统解释器。所有权限都在子进程中收紧。
//! 在 fork 前完成文件核验、规则构造、BPF 编译及字符串分配。任何一步不可用均拒绝执行。
use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
    RulesetCreatedAttr,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::{AsRawFd, FromRawFd, OwnedFd},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_OUTPUT: usize = 64 << 10;
const FD_LIMIT: u64 = 32;
const EXEC_FD_MIN: i32 = 64;

fn unavailable() -> io::Error {
    io::Error::from_raw_os_error(libc::ENOTSUP)
}
fn denied<T>(_: T) -> io::Error {
    unavailable()
}

pub(super) struct ResultData {
    pub exit: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

struct Scratch {
    folder: PathBuf,
    script: PathBuf,
}
impl Scratch {
    fn new(source: &str) -> io::Result<Self> {
        if source.is_empty() || source.len() > 256 << 10 || source.contains('\0') {
            return Err(unavailable());
        }
        let mut random = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let folder =
            std::env::temp_dir().join(format!("beeftv-skill-{:032x}", u128::from_le_bytes(random)));
        fs::DirBuilder::new().mode(0o700).create(&folder)?;
        let script = folder.join("entry");
        let scratch = Self { folder, script };
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(&scratch.script)?;
        file.write_all(source.as_bytes())?;
        file.flush()?;
        Ok(scratch)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.script);
        let _ = fs::remove_dir(&self.folder);
    }
}

fn trusted(path: &Path, directory: bool) -> io::Result<PathBuf> {
    let canonical = fs::canonicalize(path)?;
    if !canonical.starts_with("/usr") {
        return Err(unavailable());
    }
    for (i, part) in canonical.ancestors().enumerate() {
        let stat = fs::symlink_metadata(part)?;
        if stat.uid() != 0
            || stat.mode() & 0o022 != 0
            || if directory || i > 0 {
                !stat.is_dir()
            } else {
                !stat.is_file() || stat.mode() & 0o6000 != 0
            }
        {
            return Err(unavailable());
        }
    }
    Ok(canonical)
}

fn interpreter(kind: &str) -> io::Result<PathBuf> {
    // 不代表 root 运行脚本，也不尝试更改调用方用户、能力或系统策略。
    // SAFETY: 这些系统调用只读取当前进程的 UID/GID。
    if unsafe {
        libc::geteuid() == 0
            || libc::getuid() != libc::geteuid()
            || libc::getgid() != libc::getegid()
    } {
        return Err(unavailable());
    }
    let path = match kind {
        "python3" => "/usr/bin/python3",
        "bash" => "/usr/bin/bash",
        _ => return Err(unavailable()),
    };
    let binary = trusted(Path::new(path), false)?;
    if binary.parent() != Some(Path::new("/usr/bin")) {
        return Err(unavailable());
    }
    let file = binary
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(unavailable)?;
    if (kind == "bash" && file != "bash")
        || (kind == "python3"
            && !file.strip_prefix("python3.").is_some_and(|minor| {
                !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit())
            }))
    {
        return Err(unavailable());
    }
    Ok(binary)
}

fn filesystem(kind: &str, bin: &Path, script: Option<&Path>) -> io::Result<OwnedFd> {
    let mut rules = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V3))
        .map_err(denied)?
        .create()
        .map_err(denied)?;
    let loader = trusted(Path::new("/lib64/ld-linux-x86-64.so.2"), false)?;
    for file in [bin, loader.as_path()] {
        rules = rules
            .add_rule(PathBeneath::new(
                PathFd::new(file).map_err(denied)?,
                AccessFs::ReadFile | AccessFs::Execute,
            ))
            .map_err(denied)?;
    }
    let libraries = &[
        "libc.so.6",
        "libtinfo.so.6",
        "libm.so.6",
        "libz.so.1",
        "libexpat.so.1",
        "libbz2.so.1.0",
        "liblzma.so.5",
        "libcrypto.so.3",
        "libmpdec.so.3",
    ];
    for &name in libraries {
        if kind == "bash" && !matches!(name, "libc.so.6" | "libtinfo.so.6") {
            continue;
        }
        let path = Path::new("/usr/lib/x86_64-linux-gnu").join(name);
        if name != "libc.so.6" && !path.try_exists()? {
            continue;
        }
        let lib = trusted(&path, false)?;
        rules = rules
            .add_rule(PathBeneath::new(
                PathFd::new(lib).map_err(denied)?,
                AccessFs::ReadFile,
            ))
            .map_err(denied)?;
    }
    if kind == "python3" {
        let modules = trusted(
            &Path::new("/usr/lib").join(bin.file_name().ok_or_else(unavailable)?),
            true,
        )?;
        rules = rules
            .add_rule(PathBeneath::new(
                PathFd::new(modules).map_err(denied)?,
                AccessFs::ReadFile | AccessFs::ReadDir,
            ))
            .map_err(denied)?;
    }
    if let Some(path) = script {
        rules = rules
            .add_rule(PathBeneath::new(
                PathFd::new(path).map_err(denied)?,
                AccessFs::ReadFile,
            ))
            .map_err(denied)?;
    }
    Option::<OwnedFd>::from(rules).ok_or_else(unavailable)
}

fn rule(checks: &[(u8, SeccompCmpOp, u64)]) -> io::Result<SeccompRule> {
    let conditions = checks
        .iter()
        .map(|(i, op, n)| SeccompCondition::new(*i, SeccompCmpArgLen::Qword, op.clone(), *n))
        .collect::<Result<Vec<_>, _>>()
        .map_err(denied)?;
    SeccompRule::new(conditions).map_err(denied)
}

fn policy(fd: i32, name_addr: usize, argv_addr: usize) -> io::Result<BpfProgram> {
    use SeccompCmpOp::{Eq, MaskedEq};
    use libc::*;
    // 默认拒绝，特别是不提供网络、进程创建、跨进程信号、调试、IPC、挂载和写文件的系统调用。
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = [
        SYS_read,
        SYS_write,
        SYS_readv,
        SYS_writev,
        SYS_close,
        SYS_lseek,
        SYS_pread64,
        SYS_fstat,
        SYS_newfstatat,
        SYS_stat,
        SYS_lstat,
        SYS_statx,
        SYS_access,
        SYS_faccessat,
        SYS_faccessat2,
        SYS_readlink,
        SYS_readlinkat,
        SYS_getcwd,
        SYS_getdents64,
        SYS_dup,
        SYS_dup2,
        SYS_dup3,
        SYS_brk,
        SYS_mmap,
        SYS_mprotect,
        SYS_munmap,
        SYS_mremap,
        SYS_madvise,
        SYS_arch_prctl,
        SYS_set_tid_address,
        SYS_set_robust_list,
        SYS_rseq,
        SYS_futex,
        SYS_sched_yield,
        SYS_getpid,
        SYS_gettid,
        SYS_getppid,
        SYS_getuid,
        SYS_geteuid,
        SYS_getgid,
        SYS_getegid,
        SYS_getgroups,
        SYS_getpgrp,
        SYS_uname,
        SYS_getrandom,
        SYS_clock_gettime,
        SYS_gettimeofday,
        SYS_time,
        SYS_times,
        SYS_nanosleep,
        SYS_clock_nanosleep,
        SYS_getrlimit,
        SYS_getrusage,
        SYS_sigaltstack,
        SYS_rt_sigaction,
        SYS_rt_sigprocmask,
        SYS_rt_sigreturn,
        SYS_rt_sigpending,
        SYS_poll,
        SYS_ppoll,
        SYS_select,
        SYS_pselect6,
        SYS_exit,
        SYS_exit_group,
        SYS_restart_syscall,
    ]
    .into_iter()
    .map(|id| (id, vec![]))
    .collect();
    rules.insert(SYS_prlimit64, vec![rule(&[(0, Eq, 0), (2, Eq, 0)])?]);
    let unsafe_open =
        (O_ACCMODE | O_CREAT | O_TRUNC | O_APPEND | O_PATH | (O_TMPFILE & !O_DIRECTORY)) as u64;
    rules.insert(SYS_openat, vec![rule(&[(2, MaskedEq(unsafe_open), 0)])?]);
    rules.insert(SYS_open, vec![rule(&[(1, MaskedEq(unsafe_open), 0)])?]);
    // CPython 在读取入口脚本时通过 FIOCLEX 设置 close-on-exec，不开放其他 ioctl 请求。
    rules.insert(SYS_ioctl, vec![rule(&[(1, Eq, FIOCLEX)])?]);
    let fcntl = [F_GETFD, F_SETFD, F_GETFL, F_DUPFD, F_DUPFD_CLOEXEC]
        .into_iter()
        .map(|op| rule(&[(1, Eq, op as u64)]))
        .collect::<io::Result<_>>()?;
    rules.insert(SYS_fcntl, fcntl);
    // 唯一的启动通道固定到预打开且关闭于 exec 的高位 FD；进程内不准再获得该编号。
    rules.insert(
        SYS_execveat,
        vec![rule(&[
            (0, Eq, fd as u64),
            (1, Eq, name_addr as u64),
            (2, Eq, argv_addr as u64),
            (3, Eq, 0),
            (4, Eq, AT_EMPTY_PATH as u64),
        ])?],
    );
    SeccompFilter::new(
        rules,
        SeccompAction::Errno(EPERM as u32),
        SeccompAction::Allow,
        TargetArch::x86_64,
    )
    .map_err(denied)?
    .try_into()
    .map_err(denied)
}

fn spawn(kind: &str, dir: &Scratch, args: &[String]) -> io::Result<Child> {
    let bin = interpreter(kind)?;
    let landlock = filesystem(kind, &bin, Some(&dir.script))?;
    let opened = File::open(&bin)?;
    // SAFETY: fcntl 返回全新的描述符，成功后仅由 OwnedFd 持有。
    let high = unsafe { libc::fcntl(opened.as_raw_fd(), libc::F_DUPFD_CLOEXEC, EXEC_FD_MIN) };
    if high < 0 {
        return Err(io::Error::last_os_error());
    }
    let executable = unsafe { OwnedFd::from_raw_fd(high) };
    let parameters: &[&str] = match kind {
        "python3" => &[
            "/usr/bin/python3",
            "-I",
            "-S",
            "-B",
            "-X",
            "utf8",
            "./entry",
        ],
        "bash" => &["/usr/bin/bash", "--noprofile", "--norc", "-p", "./entry"],
        _ => return Err(unavailable()),
    };
    let strings = parameters
        .iter()
        .copied()
        .chain(args.iter().map(String::as_str))
        .map(CString::new)
        .collect::<Result<Vec<_>, _>>()
        .map_err(denied)?;
    let mut argv: Vec<usize> = strings.iter().map(|s| s.as_ptr() as usize).collect();
    argv.push(0);
    let empty = c"";
    let filter = policy(high, empty.as_ptr() as usize, argv.as_ptr() as usize)?;
    let mut command = Command::new("/usr/bin/false");
    command
        .current_dir(&dir.folder)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: 子进程仅做基于预制参数的系统调用，绝不分配、加锁或执行用户回调。
    // strings、argv、规则和描述符均由闭包持有。执行成功不返回，失败时必须向 spawn 返回错误。
    unsafe {
        command.pre_exec(move || {
            let _keep = &strings;
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_CLEAR_ALL,
                    0,
                    0,
                    0,
                ) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                || libc::syscall(libc::SYS_landlock_restrict_self, landlock.as_raw_fd(), 0u32) != 0
            {
                return Err(io::Error::last_os_error());
            }
            for (what, limit) in [
                (libc::RLIMIT_AS, 128 << 20),
                (libc::RLIMIT_CPU, 5),
                (libc::RLIMIT_STACK, 8 << 20),
                (libc::RLIMIT_NOFILE, FD_LIMIT),
                (libc::RLIMIT_FSIZE, 0),
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_MEMLOCK, 0),
            ] {
                let cap = libc::rlimit {
                    rlim_cur: limit,
                    rlim_max: limit,
                };
                if libc::setrlimit(what, &cap) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if seccompiler::apply_filter(&filter).is_err() {
                return Err(unavailable());
            }
            libc::syscall(
                libc::SYS_execveat,
                executable.as_raw_fd(),
                empty.as_ptr(),
                argv.as_ptr(),
                std::ptr::null::<*const libc::c_char>(),
                libc::AT_EMPTY_PATH,
            );
            Err(io::Error::last_os_error())
        });
    }
    command.spawn()
}

fn capture(mut reader: impl Read) -> io::Result<(String, bool)> {
    let mut data = Vec::new();
    let mut truncated = false;
    let mut block = [0; 8192];
    loop {
        let n = reader.read(&mut block)?;
        if n == 0 {
            break;
        }
        let take = n.min(MAX_OUTPUT - data.len());
        data.extend_from_slice(&block[..take]);
        truncated |= take < n;
    }
    let mut output = String::from_utf8_lossy(&data).into_owned();
    if output.len() > MAX_OUTPUT {
        truncated = true;
        let mut end = MAX_OUTPUT;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
    }
    Ok((output, truncated))
}

pub(super) fn configured(kind: &str) -> bool {
    interpreter(kind)
        .and_then(|path| filesystem(kind, &path, None))
        .is_ok()
}

pub(super) fn run(
    kind: &str,
    source: &str,
    args: &[String],
    input: &str,
    timeout_ms: u64,
) -> io::Result<ResultData> {
    let start = Instant::now();
    if args.len() > 64
        || args.iter().any(|s| s.len() > 4096)
        || args.iter().map(String::len).sum::<usize>() > 65536
        || input.len() > 65536
    {
        return Err(unavailable());
    }
    let scratch = Scratch::new(source)?;
    let mut child = spawn(kind, &scratch, args)?;
    let stdout = child.stdout.take().ok_or_else(unavailable)?;
    let stderr = child.stderr.take().ok_or_else(unavailable)?;
    let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
    let timeout = Duration::from_millis(timeout_ms.clamp(50, 5000));
    thread::scope(|scope| {
        let out = scope.spawn(move || capture(stdout));
        let err = scope.spawn(move || capture(stderr));
        let feed = scope.spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(5)),
                _ => {
                    timed_out = true;
                    let _ = child.kill();
                    break child.wait()?;
                }
            }
        };
        feed.join().map_err(denied)?;
        let (stdout, stdout_truncated) = out.join().map_err(denied)??;
        let (stderr, stderr_truncated) = err.join().map_err(denied)??;
        let folder = scratch.folder.to_string_lossy();
        Ok(ResultData {
            exit: status.code().unwrap_or(-1),
            timed_out: timed_out
                || status.signal() == Some(libc::SIGXCPU)
                || (status.signal() == Some(libc::SIGKILL) && start.elapsed() >= timeout),
            duration_ms: start.elapsed().as_millis() as u64,
            stdout: stdout.replace(folder.as_ref(), "<skill>"),
            stderr: stderr.replace(folder.as_ref(), "<skill>"),
            stdout_truncated,
            stderr_truncated,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_interpreters_never_fall_back_to_a_shell() {
        assert!(!configured("other"));
        assert!(run("other", "print(1)", &[], "", 500).is_err());
    }

    #[test]
    #[ignore = "needs non-root Linux x86_64, Landlock v3+, seccomp, system Python 3 and Bash"]
    fn approved_computations_use_only_supplied_argv_and_stdin() {
        for (kind, source) in [
            (
                "python3",
                "import sys, json\nprint(str(sum(json.loads(sys.stdin.read()))) + ':' + sys.argv[1])",
            ),
            (
                "bash",
                r#"IFS= read -r line; printf "%s:%s\n" "$line" "$1""#,
            ),
        ] {
            assert!(configured(kind), "unavailable: {kind}");
            let stream = if kind == "bash" { "10\n" } else { "[1,2,3,4]" };
            let info = run(kind, source, &["a b $x".into()], stream, 2500).unwrap();
            assert_eq!(info.exit, 0, "{kind}: {}", info.stderr);
            assert_eq!(info.stdout, "10:a b $x\n");
            assert!(!info.timed_out && !info.stdout_truncated && !info.stderr_truncated);
            assert!(info.duration_ms < 2500);
        }
    }

    #[test]
    #[ignore = "needs non-root Linux x86_64, Landlock v3+, seccomp and Python 3"]
    fn isolated_fixture_checks_resource_limits_and_denied_io() -> io::Result<()> {
        let unrelated = Scratch::new("fixture data")?;
        let source = r#"
import os,sys,resource,socket
assert "HOME" not in os.environ
assert resource.getrlimit(resource.RLIMIT_NOFILE)==(32,32)
assert resource.getrlimit(resource.RLIMIT_FSIZE)==(0,0)
assert resource.getrlimit(resource.RLIMIT_AS)==(128*1024*1024,128*1024*1024)
try:
    open(sys.argv[1], "rb")
except PermissionError:
    print("private")
try:
    open("output.txt","w")
except PermissionError:
    print("readonly")
try:
    socket.socket()
except PermissionError:
    print("offline")
try:
    os.kill(os.getpid(),0)
except PermissionError:
    print("no signals")
print("X"*70000,file=sys.stderr)
"#;
        let info = run(
            "python3",
            source,
            &[unrelated.script.to_string_lossy().to_string()],
            "",
            3000,
        )?;
        assert_eq!(
            info.exit,
            0,
            "{}",
            info.stderr.chars().take(300).collect::<String>()
        );
        assert_eq!(info.stdout, "private\nreadonly\noffline\nno signals\n");
        assert!(info.stderr_truncated && info.stderr.len() <= MAX_OUTPUT);
        let timed = run("python3", "while True: pass", &[], "", 200)?;
        assert!(timed.timed_out);
        Ok(())
    }
}
