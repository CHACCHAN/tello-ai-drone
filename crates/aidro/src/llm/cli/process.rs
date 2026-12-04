//! CLI を 1 回動かす: 空の作業フォルダーで起こし、stdin に書いて閉じ、stdout・stderr を集める。
//! 時間切れなら、子と、子が起こしたプロセスもまとめて止める（Unix はプロセスグループ、Windows はジョブ）。

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

/// どの CLI にも渡さない環境変数（AI.dro の .env の値。CLI は使う人自身のログインで動く）
const ALWAYS_REMOVED: [&str; 2] = ["LLM_BASE_URL", "LLM_API_KEY"];
/// stdout・stderr を集める上限（バイト）。CLI の返事は数 KB。止まらない出力でメモリを使い切らない
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
/// 窓を出さない（Windows の CREATE_NO_WINDOW）。CLI ごとに黒い窓が開かないように
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 動かし方（引数・stdin・環境変数）。
#[derive(Debug, Default)]
pub struct Invocation {
    pub args: Vec<OsString>,
    /// stdin に書く物。None なら stdin は空（null）
    pub stdin: Option<Vec<u8>>,
    /// 子に渡さない環境変数（ALWAYS_REMOVED のほかに）
    pub env_remove: Vec<&'static str>,
    /// 子に足す環境変数（試験で、親にある値が消えるかを見るため。消す方が勝つ）
    pub env: Vec<(OsString, OsString)>,
}

impl Invocation {
    pub fn arg(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I: IntoIterator<Item = S>, S: Into<OsString>>(&mut self, args: I) -> &mut Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }
}

#[derive(Debug)]
pub struct Output {
    /// 終わりの番号（シグナルで終わった時は None）
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum RunError {
    /// 実行ファイルが無い
    NotFound,
    /// 時間切れ（止めた）
    Timeout,
    Io(io::Error),
}

/// program を dir で動かし、終わるまで（最大 timeout）待つ。
pub async fn run(program: &Path, invocation: &Invocation, dir: &Path, timeout: Duration) -> Result<Output, RunError> {
    let mut command = Command::new(program);
    command
        .args(&invocation.args)
        .current_dir(dir)
        .stdin(if invocation.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in &invocation.env {
        command.env(key, value);
    }
    for key in ALWAYS_REMOVED.iter().chain(&invocation.env_remove) {
        command.env_remove(key);
    }
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let mut child = command.spawn().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => RunError::NotFound,
        _ => RunError::Io(e),
    })?;
    let mut tree = Tree::new(&child);
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let input = invocation.stdin.as_deref();
    let work = async {
        let write = async {
            if let (Some(mut pipe), Some(data)) = (stdin, input) {
                // 子が読まずに終わった時の書き損じは、終わりの番号と stderr で分かるので捨てる
                let _ = pipe.write_all(data).await;
                let _ = pipe.shutdown().await;
            }
        };
        let (_, out, err, status) = tokio::join!(write, read_all(stdout), read_all(stderr), child.wait());
        io::Result::Ok(Output { code: status?.code(), stdout: out?, stderr: err? })
    };
    let result = tokio::time::timeout(timeout, work).await;
    match result {
        Ok(Ok(output)) => {
            tree.finished();
            Ok(output)
        }
        Ok(Err(e)) => {
            tree.kill();
            let _ = child.kill().await;
            Err(RunError::Io(e))
        }
        Err(_) => {
            tree.kill();
            let _ = child.kill().await;
            Err(RunError::Timeout)
        }
    }
}

async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    if let Some(reader) = reader {
        reader.take(MAX_OUTPUT).read_to_end(&mut buf).await?;
    }
    Ok(buf)
}

/// 子と、子が起こしたプロセスのまとまり（Unix のプロセスグループ）。止める前に落とされても（呼ぶ側の取り消し）止める。
#[cfg(unix)]
struct Tree {
    /// まだ終わりを見ていない時だけ持つ（終わって回収した後のグループの番号は、ほかのプロセスに使われうる）
    pgid: Option<i32>,
}

#[cfg(unix)]
impl Tree {
    fn new(child: &Child) -> Self {
        Self { pgid: child.id().and_then(|pid| i32::try_from(pid).ok()) }
    }

    fn finished(&mut self) {
        self.pgid = None;
    }

    fn kill(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            // SAFETY: 自分で起こしたグループ（process_group(0) で、子の番号がグループの番号）に送るだけ
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

/// 子と、子が起こしたプロセスのまとまり（Windows のジョブ。閉じると中のプロセスが全部止まる）。
#[cfg(windows)]
struct Tree {
    /// ジョブのハンドル（future を Send に保つため、数で持つ）
    job: Option<isize>,
}

#[cfg(windows)]
impl Tree {
    fn new(child: &Child) -> Self {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        use windows::core::PCWSTR;

        // SAFETY: 作ったハンドルは、この中で閉じるか、Tree が持って close で閉じる
        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok();
        let Some(job) = job else { return Self { job: None } };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let assigned = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .is_ok()
            && child.raw_handle().is_some_and(|h| unsafe { AssignProcessToJobObject(job, HANDLE(h)) }.is_ok());
        if !assigned {
            let _ = unsafe { CloseHandle(job) };
            return Self { job: None };
        }
        Self { job: Some(job.0 as isize) }
    }

    /// 終わった。ジョブを閉じる（子が残したプロセスがあれば、一緒に止まる）。
    fn finished(&mut self) {
        self.close();
    }

    fn kill(&mut self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::TerminateJobObject;
        if let Some(job) = self.job {
            let _ = unsafe { TerminateJobObject(HANDLE(job as *mut _), 1) };
        }
        self.close();
    }

    fn close(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        if let Some(job) = self.job.take() {
            let _ = unsafe { CloseHandle(HANDLE(job as *mut _)) };
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    use super::*;

    fn script(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("fake");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn passes_stdin_and_collects_output() {
        let tmp = tempfile::tempdir().unwrap();
        let program = script(tmp.path(), "cat; echo err >&2; exit 3");
        let mut inv = Invocation { stdin: Some(b"hello".to_vec()), ..Invocation::default() };
        inv.arg("x");
        let out = run(&program, &inv, tmp.path(), Duration::from_secs(10)).await.unwrap();
        assert_eq!((out.code, out.stdout.as_slice(), out.stderr.as_slice()), (Some(3), &b"hello"[..], &b"err\n"[..]));
    }

    #[tokio::test]
    async fn removes_the_env_of_aidro_and_the_billing_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let program = script(tmp.path(), "env");
        let inv = Invocation {
            env: vec![
                ("LLM_API_KEY".into(), "secret".into()),
                ("LLM_BASE_URL".into(), "https://x".into()),
                ("ANTHROPIC_API_KEY".into(), "k".into()),
                ("KEEP_ME".into(), "1".into()),
            ],
            env_remove: vec!["ANTHROPIC_API_KEY"],
            ..Invocation::default()
        };
        let out = run(&program, &inv, tmp.path(), Duration::from_secs(10)).await.unwrap();
        let env = String::from_utf8(out.stdout).unwrap();
        assert!(env.contains("KEEP_ME=1"), "{env}");
        for gone in ["LLM_API_KEY", "LLM_BASE_URL", "ANTHROPIC_API_KEY"] {
            assert!(!env.contains(&format!("{gone}=")), "{gone}: {env}");
        }
    }

    #[tokio::test]
    async fn timeout_kills_the_child_and_its_children() {
        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        let program = script(tmp.path(), &format!("sleep 30 &\necho $! > '{}'\nsleep 30", pid_file.display()));
        let started = Instant::now();
        let err = run(&program, &Invocation::default(), tmp.path(), Duration::from_millis(500)).await.unwrap_err();
        assert!(matches!(err, RunError::Timeout), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        // 孫も止まっている（回収されるまで少し待つ）
        let mut alive = true;
        for _ in 0..50 {
            // SAFETY: シグナル 0 は、送らずに有るかを見るだけ
            alive = unsafe { libc::kill(pid, 0) } == 0 && !is_zombie(pid);
            if !alive {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!alive, "孫のプロセス {pid} が残っている");
    }

    fn is_zombie(pid: i32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|s| s.rsplit(')').next().is_some_and(|rest| rest.trim_start().starts_with('Z')))
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn missing_program() {
        let tmp = tempfile::tempdir().unwrap();
        let err = run(&tmp.path().join("nope"), &Invocation::default(), tmp.path(), Duration::from_secs(1)).await;
        assert!(matches!(err, Err(RunError::NotFound)), "{err:?}");
    }
}
