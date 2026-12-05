//! CLI の呼び方の試験。偽の実行ファイル（シェルのスクリプト）が、受けた引数・stdin・環境変数・作業フォルダーの
//! ファイルを書き残し、用意した出力を返す。実の CLI を呼ぶ試験は、AIDRO_TEST_CLI がある時だけ（下の real_*）。

#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
use serde_json::{Value, json};

use super::*;
use crate::llm::{Image, Kind, Turn};
#[cfg(unix)]
use crate::llm::{prompt, schema};

#[cfg(unix)]
const JPEG: &[u8] = b"\xff\xd8\xff\xe0 fake jpeg \xff\xd9";

fn request<'a>(
    kind: Kind,
    system: &'a str,
    history: &'a [Turn],
    user: &'a str,
    image: Option<Image<'a>>,
) -> Request<'a> {
    Request { kind, system, history, user, image }
}

#[test]
fn conversation_puts_the_memory_before_the_request() {
    let history = [Turn { user: "離陸して".into(), assistant: "{\"reply\":\"はい\"}".into() }];
    let r = request(Kind::Plan, "sys", &history, "[機体の状態]\n\n[ユーザーの指示]\n前へ", None);
    assert_eq!(
        conversation(&r),
        "[これまでの会話（古い順。画像は含まない）]\nユーザー: 離陸して\nあなた: {\"reply\":\"はい\"}\n\n[機体の状態]\n\n[ユーザーの指示]\n前へ"
    );
    assert_eq!(conversation(&request(Kind::Plan, "sys", &[], "前へ", None)), "前へ");
}

#[test]
fn fit_drops_old_memory_to_stay_under_the_command_line_limit() {
    let big = "あ".repeat(PROMPT_MAX_UNITS / 3);
    let history: Vec<Turn> = (0..4).map(|i| Turn { user: format!("指示 {i}"), assistant: big.clone() }).collect();
    let r = request(Kind::Plan, "sys", &history, "最後", None);
    let text = fit(&r, 100);
    assert!(text.encode_utf16().count() + 100 <= PROMPT_MAX_UNITS);
    assert!(!text.contains("指示 0") && text.contains("指示 3") && text.ends_with("最後"));
}

#[test]
fn error_lines_and_login_words() {
    let codex = b"OpenAI Codex v0.174.0\n--------\nERROR: Reconnecting... 1/5\nERROR: unexpected status 401 Unauthorized: Missing bearer\n";
    assert_eq!(error_line(codex, b""), "ERROR: unexpected status 401 Unauthorized: Missing bearer");
    assert_eq!(error_line(b"\n  first  \nsecond\n", b""), "first");
    assert_eq!(error_line(b"", b"out\n"), "out");
    assert_eq!(error_line(b"", b""), "（何も出力されませんでした）");
    for text in [
        "Not logged in · Please run /login",
        "Error: Please sign in to view account usage.",
        "authentication failed or timed out",
        "status 401",
    ] {
        assert!(looks_logged_out(text), "{text}");
    }
    assert!(!looks_logged_out("model not found"));
}

#[test]
fn messages_for_people() {
    let e = Tool::Claude.not_installed();
    assert_eq!(e.kind, ErrorKind::Unavailable);
    assert!(e.to_string().starts_with("Claude Code（claude）が見つかりません。Claude Code を入れてください"), "{e}");
    assert!(Tool::Codex.not_logged_in().to_string().contains("codex login"));
    assert!(Tool::Antigravity.not_logged_in().to_string().contains("agy を引数なしで起動"));
    let e = Tool::Codex.run_error(RunError::Timeout, Duration::from_secs(60));
    assert_eq!(
        (e.kind, e.to_string()),
        (ErrorKind::Timeout, "Codex CLI の応答が 60 秒で返らないので止めました".into())
    );
}

use crate::llm::ErrorKind;

#[cfg(unix)]
mod fake {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// 偽の CLI。rec に、受けた物（args は NUL 区切り・stdin・env・作業フォルダーのファイル）を残す。
    pub struct Fake {
        _tmp: tempfile::TempDir,
        pub program: PathBuf,
        pub rec: PathBuf,
    }

    impl Fake {
        /// stdout に出す物・終わりの番号・stderr。codex の時は -o のファイルにも stdout と同じ物を書く。
        pub fn new(stdout: &str, code: i32, stderr: &str) -> Self {
            Self::with_body(stdout, stderr, &format!("exit {code}"))
        }

        pub fn with_body(stdout: &str, stderr: &str, tail: &str) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let rec = tmp.path().join("rec");
            std::fs::create_dir(&rec).unwrap();
            std::fs::write(rec.join("out"), stdout).unwrap();
            std::fs::write(rec.join("err"), stderr).unwrap();
            let r = rec.display();
            let script = format!(
                r#"#!/bin/sh
: > '{r}/args'
prev=""
for a in "$@"; do
  printf '%s\0' "$a" >> '{r}/args'
  if [ "$prev" = "-o" ]; then cp '{r}/out' "$a"; fi
  prev="$a"
done
cat > '{r}/stdin'
env > '{r}/env'
pwd > '{r}/pwd'
ls -A > '{r}/files'
for f in system.txt schema.json frame.jpg; do [ -f "$f" ] && cp "$f" '{r}/'; done
cat '{r}/out'
cat '{r}/err' >&2
{tail}
"#
            );
            let program = tmp.path().join("fake-cli");
            std::fs::write(&program, script).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self { _tmp: tmp, program, rec }
        }

        pub fn cli(&self, tool: Tool, model: &str) -> Cli {
            Cli::new(tool, model).with_program(self.program.clone(), Duration::from_secs(20))
        }

        /// 受けた引数（空の引数 --tools "" も 1 つに数える）。
        pub fn args(&self) -> Vec<String> {
            let raw = std::fs::read(self.rec.join("args")).unwrap();
            let mut parts: Vec<String> =
                raw.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
            parts.pop(); // 最後の NUL の後ろ
            parts
        }

        pub fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.rec.join(name)).unwrap_or_default()
        }

        pub fn bytes(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.rec.join(name)).unwrap_or_default()
        }
    }

    fn plan_reply() -> Value {
        json!({"look": false, "thought": "地上なので離陸", "reply": "離陸します", "commands": [
            {"action": "takeoff", "direction": null, "amount": null, "value": null, "label": null, "query": null,
             "ymin": null, "xmin": null, "ymax": null, "xmax": null}]})
    }

    fn image() -> Image<'static> {
        Image { jpeg: JPEG }
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
    }

    #[tokio::test]
    async fn claude_text_only() {
        let out = json!({"type": "result", "subtype": "success", "is_error": false, "result": "x", "structured_output": plan_reply()});
        let fake = Fake::new(&out.to_string(), 0, "");
        let mut cli = fake.cli(Tool::Claude, "haiku");
        cli.extra_env = vec![
            ("ANTHROPIC_API_KEY".into(), "sk-ant".into()),
            ("LLM_API_KEY".into(), "sk".into()),
            ("CLAUDECODE".into(), "1".into()),
        ];
        let history = [Turn { user: "こんにちは".into(), assistant: "{}".into() }];
        let r = request(Kind::Plan, &prompt::SYSTEM, &history, "[ユーザーの指示]\n離陸して", None);
        let value = cli.complete(&r).await.unwrap();
        assert_eq!(value, plan_reply());

        let args = fake.args();
        assert_eq!(&args[..3], ["-p", "--output-format", "json"]);
        assert_eq!(after(&args, "--model"), Some("haiku"));
        let schema: Value = serde_json::from_str(after(&args, "--json-schema").unwrap()).unwrap();
        assert_eq!(schema, *schema::PLAN);
        assert!(after(&args, "--system-prompt-file").unwrap().ends_with("/system.txt"));
        assert_eq!(after(&args, "--max-turns"), Some("3"));
        assert_eq!(after(&args, "--permission-mode"), Some("dontAsk"));
        assert_eq!(after(&args, "--tools"), Some(""), "道具を全部外す");
        for flag in ["--no-session-persistence", "--safe-mode", "--strict-mcp-config"] {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
        assert!(!args.iter().any(|a| a == "--input-format"));
        assert_eq!(fake.read("system.txt"), *prompt::SYSTEM);
        assert_eq!(fake.read("stdin"), conversation(&r));
        let env = fake.read("env");
        for gone in ["ANTHROPIC_API_KEY=", "LLM_API_KEY=", "CLAUDECODE="] {
            assert!(!env.lines().any(|l| l.starts_with(gone)), "{gone}");
        }
        // 作業フォルダーは 1 回ごとの空のフォルダー（終わったら消える）
        let pwd = fake.read("pwd");
        assert!(pwd.contains("aidro-llm-"), "{pwd}");
        assert!(!Path::new(pwd.trim()).exists());
    }

    #[tokio::test]
    async fn claude_with_an_image_uses_stream_json() {
        let lines = [
            json!({"type": "system", "subtype": "init"}),
            json!({"type": "assistant", "message": {}}),
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "",
                   "structured_output": {"found": true, "ymin": 500, "xmin": 800, "ymax": 700, "xmax": 970}}),
        ];
        let stdout = lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let fake = Fake::new(&stdout, 0, "");
        let r = request(Kind::Locate, "探す", &[], "「箱」を探してください。", Some(image()));
        let value = fake.cli(Tool::Claude, "").complete(&r).await.unwrap();
        assert_eq!(value["xmin"], 800);

        let args = fake.args();
        assert_eq!(&args[..6], ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
        assert_eq!(after(&args, "--model"), None, "空のモデルは CLI の既定");
        let schema: Value = serde_json::from_str(after(&args, "--json-schema").unwrap()).unwrap();
        assert_eq!(schema, *schema::LOCATE);
        let stdin = fake.read("stdin");
        assert!(stdin.ends_with('\n') && stdin.lines().count() == 1);
        let line: Value = serde_json::from_str(stdin.trim()).unwrap();
        assert_eq!(line["type"], "user");
        assert_eq!(line["parent_tool_use_id"], Value::Null);
        let content = line["message"]["content"].as_array().unwrap();
        assert_eq!(content[0], json!({"type": "text", "text": "「箱」を探してください。"}));
        assert_eq!(content[1]["source"]["media_type"], "image/jpeg");
        let data = content[1]["source"]["data"].as_str().unwrap();
        use base64::Engine;
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(data).unwrap(), JPEG);
    }

    #[tokio::test]
    async fn claude_errors() {
        let r = request(Kind::Stop, "sys", &[], "x", None);
        let logged_out = json!({"type": "result", "subtype": "success", "is_error": true, "result": "Not logged in · Please run /login"});
        let fake = Fake::new(&logged_out.to_string(), 1, "");
        let e = fake.cli(Tool::Claude, "").complete(&r).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable);
        assert!(e.to_string().contains("claude auth login"), "{e}");

        let failed = json!({"type": "result", "subtype": "error_max_turns", "is_error": true, "result": ""});
        let fake = Fake::new(&failed.to_string(), 1, "");
        let e = fake.cli(Tool::Claude, "").complete(&r).await.unwrap_err();
        assert_eq!(e.to_string(), "Claude Code のエラー: error_max_turns");

        let fake = Fake::new("", 1, "error: unknown option '--safe-mode'\n");
        let e = fake.cli(Tool::Claude, "").complete(&r).await.unwrap_err();
        assert_eq!(e.to_string(), "Claude Code のエラー: error: unknown option '--safe-mode'");

        // 構造化出力が無ければ result の文から読む
        let text = json!({"type": "result", "is_error": false, "result": "```json\n{\"stop\": true, \"reply\": \"止まります\"}\n```"});
        let fake = Fake::new(&text.to_string(), 0, "");
        assert_eq!(fake.cli(Tool::Claude, "").complete(&r).await.unwrap()["stop"], true);
    }

    #[tokio::test]
    async fn codex_command_line_and_reply() {
        let fake = Fake::new(&plan_reply().to_string(), 0, "OpenAI Codex v0.174.0\n");
        let mut cli = fake.cli(Tool::Codex, "gpt-6-luna");
        cli.extra_env = vec![("OPENAI_API_KEY".into(), "sk".into()), ("LLM_BASE_URL".into(), "u".into())];
        let r = request(Kind::Plan, &prompt::SYSTEM, &[], "離陸して", Some(image()));
        assert_eq!(cli.complete(&r).await.unwrap(), plan_reply());

        let args = fake.args();
        // 道は CLI に渡した物（-C の後）から作る。CLI が見た作業フォルダー（pwd）は、リンクをたどった実の道
        // （macOS の一時フォルダーは /var → /private/var のリンク）なので、同じフォルダーかを後ろの一致で見る
        let work = args[args.iter().position(|a| a == "-C").expect("-C が無い") + 1].clone();
        let dir = Path::new(&work).parent().unwrap().to_owned();
        let pwd = fake.read("pwd");
        assert!(pwd.trim().ends_with(&dir.display().to_string()), "{pwd} と {}", dir.display());
        let system = dir.join("system.txt").display().to_string();
        let want: Vec<String> = [
            "exec",
            "--ephemeral",
            "--skip-git-repo-check",
            "--ignore-user-config",
            "-C",
            &work,
            "-s",
            "read-only",
            "-c",
            "approval_policy=never",
            "-c",
            "web_search=disabled",
            "-c",
            "features.shell_tool=false",
            "-c",
            "features.view_image=false",
            "-c",
            "features.multi_agent=false",
            "-c",
            "features.apps=false",
            "-c",
            "project_doc_max_bytes=0",
            "-c",
            &format!("model_instructions_file='{system}'"),
            "-i",
            "frame.jpg",
            "--color",
            "never",
            "-m",
            "gpt-6-luna",
            "-c",
            "model_reasoning_effort=low",
            "--output-schema",
            "schema.json",
            "-o",
            "last.json",
            "-",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(args, want);
        assert_eq!(fake.read("system.txt"), *prompt::SYSTEM);
        assert_eq!(serde_json::from_str::<Value>(&fake.read("schema.json")).unwrap(), *schema::PLAN);
        assert_eq!(fake.bytes("frame.jpg"), JPEG);
        assert_eq!(fake.read("stdin"), "離陸して");
        assert!(fake.read("files").lines().any(|f| f == "work"));
        let env = fake.read("env");
        assert!(!env.contains("OPENAI_API_KEY=") && !env.contains("LLM_BASE_URL="), "{env}");
    }

    #[tokio::test]
    async fn codex_without_image_or_model_and_errors() {
        let fake = Fake::new("{\"stop\": false, \"reply\": \"\"}", 0, "");
        let r = request(Kind::Stop, "sys", &[], "x", None);
        assert_eq!(fake.cli(Tool::Codex, "").complete(&r).await.unwrap()["stop"], false);
        let args = fake.args();
        assert!(!args.iter().any(|a| a == "-i" || a == "-m"), "{args:?}");

        let stderr = "OpenAI Codex v0.174.0\nERROR: Reconnecting... 1/5\nERROR: unexpected status 401 Unauthorized: Missing bearer\n";
        let fake = Fake::new("", 1, stderr);
        let e = fake.cli(Tool::Codex, "").complete(&r).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable);
        assert!(e.to_string().contains("codex login"), "{e}");

        let fake = Fake::new("", 1, "OpenAI Codex v0.174.0\nERROR: The model `gpt-x` does not exist\n");
        let e = fake.cli(Tool::Codex, "gpt-x").complete(&r).await.unwrap_err();
        assert_eq!(e.to_string(), "Codex CLI のエラー: ERROR: The model `gpt-x` does not exist");
    }

    #[tokio::test]
    async fn antigravity_command_line_and_reply() {
        let out =
            json!({"conversation_id": "c", "status": "SUCCESS", "response": "x", "structured_output": plan_reply()});
        let fake = Fake::new(&out.to_string(), 0, "");
        let mut cli = fake.cli(Tool::Antigravity, "gemini-4-hydrogen-low");
        cli.timeout = Duration::from_secs(90);
        let r = request(Kind::Plan, &prompt::SYSTEM, &[], "[ユーザーの指示]\nあの箱に近づいて", Some(image()));
        assert_eq!(cli.complete(&r).await.unwrap(), plan_reply());

        let args = fake.args();
        assert_eq!(args[0], "-p");
        let prompt_text = &args[1];
        assert!(prompt_text.starts_with(prompt::SYSTEM.as_str()), "system の文が頭");
        assert!(prompt_text.contains("[ユーザーの指示]\nあの箱に近づいて"));
        assert!(prompt_text.ends_with("./frame.jpg に置いた。必ず開いて見てから答える）"));
        assert_eq!(
            &args[2..],
            [
                "--output-format",
                "json",
                "--json-schema",
                "schema.json",
                "--model",
                "gemini-4-hydrogen-low",
                "--effort",
                "low",
                "--sandbox",
                "--disable-slash-commands",
                "--print-timeout",
                "80s",
            ]
        );
        assert_eq!(fake.read("stdin"), "", "stdin は空");
        assert_eq!(fake.bytes("frame.jpg"), JPEG);
        assert_eq!(serde_json::from_str::<Value>(&fake.read("schema.json")).unwrap(), *schema::PLAN);
    }

    #[tokio::test]
    async fn antigravity_replies_and_errors() {
        let r = request(Kind::Stop, "sys", &[], "x", None);
        let text = json!({"status": "SUCCESS", "response": "{\"stop\": true, \"reply\": \"止まります\"}\n", "structured_output": null});
        let fake = Fake::new(&text.to_string(), 0, "");
        assert_eq!(fake.cli(Tool::Antigravity, "").complete(&r).await.unwrap()["stop"], true);
        assert!(!fake.args().iter().any(|a| a == "--model"));

        let auth =
            json!({"status": "ERROR", "error": "authentication failed or timed out", "finished_reason": "error"});
        let fake = Fake::new(&auth.to_string(), 1, "Authentication required. Please visit the URL to log in:\n");
        let e = fake.cli(Tool::Antigravity, "").complete(&r).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable, "{e}");

        let fake = Fake::new("", 3, "something\nAGY_ERROR: {\"code\": 429, \"message\": \"quota exceeded\"}\n");
        let e = fake.cli(Tool::Antigravity, "").complete(&r).await.unwrap_err();
        assert_eq!(e.to_string(), "Antigravity CLI のエラー: quota exceeded");

        let fake = Fake::new("", 1, "flag provided but not defined: -x\n");
        let e = fake.cli(Tool::Antigravity, "").complete(&r).await.unwrap_err();
        assert_eq!(e.to_string(), "Antigravity CLI に渡した入力が不正です: flag provided but not defined: -x");

        let late = json!({"status": "ERROR", "error": "print timeout exceeded"});
        let fake = Fake::new(&late.to_string(), 1, "");
        assert_eq!(fake.cli(Tool::Antigravity, "").complete(&r).await.unwrap_err().kind, ErrorKind::Timeout);
    }

    #[tokio::test]
    async fn timeout_kills_the_cli() {
        let fake = Fake::with_body("", "", "sleep 30");
        let cli = Cli::new(Tool::Claude, "").with_program(fake.program.clone(), Duration::from_secs(1));
        let started = std::time::Instant::now();
        let e = cli.complete(&request(Kind::Stop, "sys", &[], "x", None)).await.unwrap_err();
        assert_eq!(
            (e.kind, e.to_string()),
            (ErrorKind::Timeout, "Claude Code の応答が 1 秒で返らないので止めました".into())
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn missing_program_means_not_installed() {
        let cli = Cli::new(Tool::Codex, "").with_program("/nonexistent/codex".into(), Duration::from_secs(1));
        let e = cli.complete(&request(Kind::Stop, "sys", &[], "x", None)).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable);
        assert!(e.to_string().starts_with("Codex CLI（codex）が見つかりません。"), "{e}");
    }

    #[tokio::test]
    async fn login_checks() {
        let ok = Fake::new("{\"loggedIn\": true}", 0, "");
        assert!(login(Tool::Claude, &ok.program).await.is_ok());
        assert_eq!(ok.args(), ["auth", "status"]);

        let out = Fake::new("{\"loggedIn\": false}", 1, "");
        let e = login(Tool::Claude, &out.program).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable);
        assert!(e.to_string().contains("claude auth login"));

        let codex = Fake::new("", 1, "Not logged in\n");
        assert!(login(Tool::Codex, &codex.program).await.unwrap_err().to_string().contains("codex login"));
        assert_eq!(codex.args(), ["login", "status"]);

        let agy = Fake::new(
            "",
            1,
            "Error: Please sign in to view account usage. Launch the CLI without arguments to sign in.\n",
        );
        assert!(login(Tool::Antigravity, &agy.program).await.unwrap_err().to_string().contains("agy を引数なしで起動"));
        assert_eq!(agy.args(), ["usage", "--output-format", "json"]);
        // agy の 1 は、ログイン以外の誤りにも使う
        let agy = Fake::new("", 1, "Error: network unreachable\n");
        let e = login(Tool::Antigravity, &agy.program).await.unwrap_err();
        assert_eq!(e.to_string(), "Antigravity CLI のエラー: Error: network unreachable");
    }

    #[test]
    fn finds_programs_on_the_path_only_when_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("claude"), "").unwrap(); // 実行できない
        std::fs::write(b.join("claude"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(b.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let names = names(Tool::Claude);
        assert_eq!(names, ["claude"]);
        assert_eq!(find_in(&names, &[a.clone(), b.clone()]), Some(b.join("claude")));
        assert_eq!(find_in(&names, &[a]), None);
        assert!(known_places(Tool::Codex).iter().any(|p| p.ends_with(".local/bin/codex")));
        assert!(known_places(Tool::Antigravity).contains(&PathBuf::from("/opt/homebrew/bin/agy")));
    }
}

/// 実の CLI を呼ぶ確かめ（AIDRO_TEST_CLI=claude,codex,agy で選ぶ。ログインした CLI が要る。少しお金・枠を使う）。
///
/// `AIDRO_TEST_CLI=claude,codex,agy cargo nextest run --run-ignored only real_`
mod real {
    use std::time::Instant;

    use super::*;
    use crate::llm::{Agent, Backend, Camera, Command, Memory, State};

    fn wanted(name: &str) -> bool {
        std::env::var("AIDRO_TEST_CLI").is_ok_and(|v| v.split(',').any(|x| x.trim() == name))
    }

    /// 480×320 の絵: クリーム色の部屋の、右下の床に段ボール箱（茶色・上にテープ）、左に青いボール。
    fn picture() -> Vec<u8> {
        let (w, h) = (480usize, 320usize);
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let mut c = if y < 240 { [245, 236, 220] } else { [222, 205, 180] };
                // 段ボール箱（x 0.80〜0.95・y 0.50〜0.70）
                if (384..456).contains(&x) && (160..224).contains(&y) {
                    c = if (414..426).contains(&x) && y < 192 { [235, 170, 60] } else { [181, 136, 90] };
                    if y < 168 {
                        c = [150, 110, 70];
                    }
                }
                // 青いボール（中心 100, 200・半径 24）
                let (dx, dy) = (x as i64 - 100, y as i64 - 200);
                if dx * dx + dy * dy < 24 * 24 {
                    c = [40, 90, 200];
                }
                rgb[(y * w + x) * 3..][..3].copy_from_slice(&c);
            }
        }
        let mut out = Vec::new();
        jpeg_encoder::Encoder::new(&mut out, 80)
            .encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        out
    }

    async fn run(tool: Tool, name: &str, model: &str) {
        if !wanted(name) {
            eprintln!("AIDRO_TEST_CLI に {name} が無いので飛ばします");
            return;
        }
        let started = Instant::now();
        check(tool).await.unwrap_or_else(|e| panic!("{name} を使えません: {e}"));
        eprintln!("{name}: ログインの確かめ {:.1} 秒", started.elapsed().as_secs_f64());
        let agent = Agent { backend: Backend::Cli(Cli::new(tool, model)), memory: Mutex::new(Memory::default()) };

        let state = State { session: 1, connected: true, battery: Some(80), height_cm: Some(0), ..State::default() };
        let started = Instant::now();
        let plan = agent.think("離陸して", &state, Camera::Missing, true).await.unwrap();
        eprintln!("{name}: 文だけ {:.1} 秒 {plan:?}", started.elapsed().as_secs_f64());
        assert_eq!(plan.commands.first().map(|s| &s.command), Some(&Command::Takeoff), "{plan:?}");

        let jpeg = picture();
        let started = Instant::now();
        let found = agent.locate("段ボール箱", "cardboard box", Image { jpeg: &jpeg }).await.unwrap();
        eprintln!("{name}: 画像 {:.1} 秒 {found:?}", started.elapsed().as_secs_f64());
        let b = found.expect("箱が見つからない");
        // 箱は右下（x 800〜950・y 500〜700）
        assert!(b.xmin >= 600 && b.xmax >= 850 && b.ymin >= 300 && b.ymax <= 900, "{b:?}");
    }

    use std::sync::Mutex;

    #[tokio::test]
    #[ignore = "実の claude を呼ぶ（AIDRO_TEST_CLI=claude）"]
    async fn real_claude() {
        run(Tool::Claude, "claude", "haiku").await;
    }

    #[tokio::test]
    #[ignore = "実の codex を呼ぶ（AIDRO_TEST_CLI=codex）"]
    async fn real_codex() {
        run(Tool::Codex, "codex", "gpt-6-luna").await;
    }

    #[tokio::test]
    #[ignore = "実の agy を呼ぶ（AIDRO_TEST_CLI=agy）"]
    async fn real_agy() {
        run(Tool::Antigravity, "agy", "gemini-4-hydrogen-low").await;
    }
}

#[test]
fn reads_the_model_lists_of_codex_and_agy() {
    // codex debug models（v0.174 の形を縮めた物）: 隠したモデルと、画像を入力できないモデルは出さない
    let codex = br#"{"models":[
        {"slug":"gpt-6.2-sol","display_name":"GPT-6.2-Sol","visibility":"list","input_modalities":["text","image"]},
        {"slug":"gpt-reserve","display_name":"GPT-Reserve","visibility":"hide","input_modalities":["text","image"]},
        {"slug":"gpt-text","display_name":"Text only","visibility":"list","input_modalities":["text"]}
    ]}"#;
    assert_eq!(codex::models(codex), [Model { id: "gpt-6.2-sol".into(), label: "GPT-6.2-Sol".into() }]);
    assert!(codex::models(b"not json").is_empty());

    // agy models（v1.5.24）: 頭の「Fetching…」は飛ばす
    let agy = b"Fetching available models...\ngemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\r\nclaude-opus-5-5-low\tClaude Opus 5.5 (Low)\n";
    let ids: Vec<String> = agy::models(agy).into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["gemini-4-hydrogen-low", "claude-opus-5-5-low"]);
}

#[test]
fn claude_code_offers_its_aliases() {
    let models = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(models(Tool::Claude)).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["fable", "opus", "sonnet", "haiku"]);
    // config.toml を読む時の決まりでも、Claude Code のモデルとみなされる
    assert!(ids.iter().all(|id| crate::config::foreign_model(crate::config::Backend::Claude, id).is_none()));
}
