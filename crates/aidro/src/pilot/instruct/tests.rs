//! 指示の流れの試験: 偽の Tello（tello::fake）と偽の LLM（llm::fake）につないで、考える → 実行する → 確かめる、
//! 処理中の発話（止める・断る）、LLM の誤り、映像を見るかを確かめる。推論は無い（接近は「使えません」になる）。

use std::sync::atomic::AtomicUsize;

use serde_json::json;

use super::*;
use crate::llm::fake::{Reply, Server, agent, llm, ok};
use crate::tello::fake::Rig;

/// 試験の 1 つの待ちの上限
const PATIENCE: Duration = Duration::from_secs(10);

struct Bench {
    rig: Rig,
    pilot: Arc<Pilot>,
    server: Server,
    watchers: Arc<AtomicUsize>,
}

impl Bench {
    async fn new(rig: Rig, replies: Vec<Reply>) -> Self {
        let (server, url) = Server::start(replies).await;
        let watchers = Arc::new(AtomicUsize::new(1));
        let tracking = Arc::new(Tracking::new(
            None,
            Some("推論なし（試験）".into()),
            rig.drone.clone(),
            Arc::clone(&rig.video),
            Arc::clone(&rig.events),
            Arc::clone(&watchers),
        ));
        let status = llm::Status { available: true, reason: None, label: "試験".into() };
        let pilot = Pilot::with(
            agent(&url),
            llm(Some(&url)),
            status,
            rig.drone.clone(),
            Arc::clone(&rig.video),
            tracking,
            Arc::clone(&rig.events),
            Duration::from_millis(10),
        );
        Self { rig, pilot, server, watchers }
    }

    fn events(&self) -> Vec<(String, String, Value)> {
        self.rig.events.since(0).1.into_iter().map(|e| (e.kind, e.message, e.data)).collect()
    }

    fn logged(&self, kind: &str, part: &str) -> bool {
        self.events().iter().any(|(k, m, _)| k == kind && m.contains(part))
    }

    async fn until(&self, what: &str, f: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !f(self) {
            assert!(Instant::now() < deadline, "待ちきれません: {what}\n{:#?}", self.events());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// 最後の LLM への問い合わせの、利用者の文。
    fn last_user_text(&self) -> String {
        let last = self.server.last();
        let messages = last["messages"].as_array().unwrap();
        messages.last().unwrap()["content"][0]["text"].as_str().unwrap().to_owned()
    }
}

fn plan(thought: &str, reply: &str, commands: Value) -> Reply {
    ok(json!({"look": false, "thought": thought, "reply": reply, "commands": commands}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_the_plan_and_then_checks_the_result() {
    let rig = Rig::flying().await;
    let b = Bench::new(
        rig,
        vec![
            plan("前に進む", "進みます", json!([{"action": "manual_move", "direction": "forward", "amount": 500}])),
            plan("着いた", "着きました", json!([])),
        ],
    )
    .await;
    let done = b.pilot.instruct("  前に進んで  ", false).await.unwrap();
    assert_eq!((done.thought.as_str(), done.reply.as_str(), done.used_image), ("前に進む", "進みます", false));
    let r = &done.results[0];
    assert_eq!((r.action.as_str(), r.status, r.label.as_str()), ("forward", StepStatus::Ok, "前進 80cm"));
    assert_eq!((r.value.clone(), r.requested.clone()), (json!(80), json!(500)));
    assert_eq!(r.note, "安全制限: 500cm → 80cm");
    assert_eq!(b.rig.fake.count("forward 80"), 1);
    assert!(b.logged("user", "前に進んで"));
    assert!(b.logged("command", "前進 80cm"));
    assert!(!b.rig.drone.status().executing, "終わったら実行中でない");

    // 動いた後に、裏で確かめる（考えと返事に check が付く）
    b.until("確かめの返事", |b| {
        b.events().iter().any(|(k, m, d)| k == "reply" && m == "着きました" && d["check"] == true)
    })
    .await;
    assert!(b.logged("system", "結果を確かめています（1/2）"));
    let text = b.last_user_text();
    assert!(text.contains("前に進んで") && text.contains("前進 80cm=成功"), "{text}");
    b.rig.drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_by_state_and_reports_rejected_items() {
    let rig = Rig::new().await; // つないでいない
    let commands = json!([
        {"action": "takeoff"},
        {"action": "jump"},
        {"action": "land"},
    ]);
    let explained =
        plan("", "Tello につながっていないので、離陸できませんでした。接続してからもう一度どうぞ", json!([]));
    let b = Bench::new(rig, vec![plan("", "離陸します", commands), explained]).await;
    let done = b.pilot.instruct("離陸してジャンプ", true).await.unwrap();
    let got: Vec<_> = done.results.iter().map(|r| (r.action.as_str(), r.status, r.note.as_str())).collect();
    assert_eq!(
        got,
        [
            ("takeoff", StepStatus::Skipped, "未接続のため実行しません（シミュレーション）"),
            ("jump", StepStatus::Rejected, got[1].2),
            ("land", StepStatus::Skipped, "前のステップが失敗したため実行しません"),
        ]
    );
    assert_eq!(done.results[1].label, "jump");
    assert_eq!(done.rejected.len(), 2);
    assert_eq!(done.rejected[0]["command"], json!({"action": "jump"}));
    assert!(b.events().iter().any(|(k, m, d)| k == "user" && m == "離陸してジャンプ" && d["source"] == "voice"));
    // 失敗したので、先の返事（離陸します）ではなく、何が起きたかを LLM に話してもらう（操作はさせない）
    assert_eq!(done.reply, "Tello につながっていないので、離陸できませんでした。接続してからもう一度どうぞ");
    assert!(b.events().iter().any(|(k, _, d)| k == "reply" && d["trouble"] == true));
    let text = b.last_user_text();
    assert!(text.contains("［失敗］直前の指示「離陸してジャンプ」") && text.contains("未接続"), "{text}");
    assert_eq!(b.server.requests().len(), 2, "動いていないので確かめない（説明の 1 回だけ）");
    b.rig.drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn looks_at_the_latest_frame_when_asked() {
    let rig = Rig::new().await;
    rig.video.publish(64, 48, vec![120; 64 * 48 * 3]);
    let b = Bench::new(
        rig,
        vec![
            ok(json!({"look": true, "thought": "見たい", "commands": []})),
            plan("箱が見える", "箱があります", json!([])),
        ],
    )
    .await;
    let done = b.pilot.instruct("何が見える?", false).await.unwrap();
    assert!(done.used_image);
    assert_eq!(done.reply, "箱があります");
    let requests = b.server.requests();
    assert_eq!(requests.len(), 2);
    let first = requests[0]["messages"].as_array().unwrap().last().unwrap()["content"].as_array().unwrap().len();
    let second = &requests[1]["messages"].as_array().unwrap().last().unwrap()["content"];
    assert_eq!(first, 1, "1 回目は画像なし");
    assert_eq!(second[1]["type"], "image_url", "2 回目は画像を付ける");
    assert!(b.events().iter().any(|(k, _, d)| k == "thought" && d["image"] == true));
    b.rig.drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_busy_stops_and_anything_else_is_refused() {
    let rig = Rig::flying().await;
    let b = Bench::new(
        rig,
        vec![
            Reply::Slow(Duration::from_millis(800)),
            ok(json!({"stop": false, "reply": ""})),
            ok(json!({"stop": true, "reply": "止まります！"})),
        ],
    )
    .await;
    let epoch = b.rig.drone.epoch();
    let first = {
        let pilot = Arc::clone(&b.pilot);
        tokio::spawn(async move { pilot.instruct("ゆっくり考えて", false).await })
    };
    b.until("1 つ目を考え始める", |b| b.server.requests().len() == 1).await;
    assert_eq!(b.pilot.agent_json()["busy"], true);

    let refused = b.pilot.instruct("今日の天気は?", false).await.unwrap_err();
    assert_eq!((refused.code, refused.code.http()), (Code::Busy, 409));
    assert!(b.logged("system", "この指示は受け付けませんでした"));

    let stopped = b.pilot.instruct("ちょっと待った", true).await.unwrap();
    assert_eq!(stopped.reply, "止まります！");
    assert_eq!(stopped.thought, STOPPED_THOUGHT);
    assert!(stopped.stopped.as_ref().is_some_and(|s| s.ok), "{stopped:?}");
    assert_ne!(b.rig.drone.epoch(), epoch, "前の計画は取り消す");
    assert!(first.await.unwrap().is_ok());
    b.rig.drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_errors_and_unavailable_llm() {
    let rig = Rig::new().await;
    let b =
        Bench::new(rig, vec![Reply::Status(401, json!({"error": {"message": "Incorrect API key provided"}}))]).await;
    assert_eq!(b.pilot.instruct("   ", false).await.unwrap_err().code, Code::Empty);
    let failed = b.pilot.instruct("離陸して", false).await.unwrap_err();
    assert_eq!(failed.code, Code::Failed);
    assert!(b.logged("error", &failed.error), "{failed:?}");
    assert!(b.pilot.unavailable().is_none(), "API の誤りでは使えない様子にしない");

    *b.pilot.status() =
        llm::Status { available: false, reason: Some("ログインしていません".into()), label: "x".into() };
    let refused = b.pilot.instruct("離陸して", false).await.unwrap_err();
    assert_eq!((refused.code, refused.error.as_str()), (Code::Unavailable, "ログインしていません"));
    assert_eq!(b.pilot.agent_json()["reason"], "ログインしていません");
    b.rig.drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_instruction_cuts_the_check_short() {
    let rig = Rig::flying().await;
    let b = Bench::new(
        rig,
        vec![
            plan("", "上がります", json!([{"action": "manual_move", "direction": "up", "amount": 30}])),
            Reply::Slow(Duration::from_secs(5)),
            plan("", "はい", json!([])),
        ],
    )
    .await;
    b.pilot.instruct("上がって", false).await.unwrap();
    b.until("確かめで考え始める", |b| b.server.requests().len() == 2).await;
    let started = Instant::now();
    let done = b.pilot.instruct("こんにちは", false).await.unwrap();
    assert_eq!(done.reply, "はい");
    assert!(started.elapsed() < Duration::from_secs(3), "確かめを待たない: {:?}", started.elapsed());
    b.rig.drone.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn targets_need_a_screen_and_inference() {
    let rig = Rig::flying().await;
    // 映像はある（無いと、映像の要る計画として先に断る。refuse_without_video）
    rig.video.publish(64, 48, vec![120; 64 * 48 * 3]);
    let approach = json!([
        {"action": "approach_target", "label": "赤い箱", "query": "red box"},
        {"action": "manual_move", "direction": "up", "amount": 30},
    ]);
    // 映像を見ずに接近を返すと、映像を付けて聞き直し、失敗を説明させるので、1 つの指示に 3 回答える
    let b = Bench::new(rig, (0..6).map(|_| plan("", "", approach.clone())).collect()).await;
    let done = b.pilot.instruct("箱に近づいて", false).await.unwrap();
    let got: Vec<_> = done.results.iter().map(|r| (r.status, r.note.as_str())).collect();
    assert_eq!(
        got,
        [
            (StepStatus::Error, "目標への接近は使えません: 推論なし（試験）"),
            (StepStatus::Skipped, "前のステップが失敗したため実行しません"),
        ]
    );
    b.watchers.store(0, Ordering::SeqCst);
    let done = b.pilot.instruct("箱に近づいて", false).await.unwrap();
    assert!(
        done.results[0]
            .note
            .ends_with("操作画面との接続が無いため接近を始めません（画面を開いたまま指示してください）")
    );
    assert_eq!(b.rig.fake.count("up 30"), 0);
    b.rig.drone.shutdown().await;
}

#[test]
fn only_real_trouble_is_explained() {
    let result = |status: StepStatus| StepResult {
        action: "x".into(),
        value: Value::Null,
        requested: Value::Null,
        status,
        note: String::new(),
        label: String::new(),
        started: false,
        moves: false,
        checked: false,
    };
    let explained = |s: &[StepStatus]| needs_explaining(&s.iter().map(|&s| result(s)).collect::<Vec<_>>());
    use StepStatus::{Aborted, Error, Ok, Rejected, Skipped};
    assert!(explained(&[Error, Skipped]));
    assert!(explained(&[Ok, Rejected]));
    assert!(explained(&[Skipped]), "未接続で何も動かなかった");
    assert!(!explained(&[Ok, Skipped]), "接近を始めた後・数の上限の見送り");
    assert!(!explained(&[Ok, Aborted]), "止めるボタン");
    assert!(!explained(&[Ok]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_that_only_returns_refused_commands_is_explained() {
    // 確かめで、断る操作（不正な宙返り）だけが返った: 「できました」にせず、断った事を説明させる
    let rig = Rig::flying().await;
    let b = Bench::new(
        rig,
        vec![
            plan("前に進む", "進みます", json!([{"action": "manual_move", "direction": "forward", "amount": 30}])),
            plan("回る", "回ります", json!([{"action": "flip", "value": "x"}])),
            plan("説明", "宙返りの向きが分からず、実行しませんでした", json!([])),
        ],
    )
    .await;
    b.pilot.instruct("進んで宙返り", false).await.unwrap();
    b.until("失敗の説明", |b| b.logged("reply", "宙返りの向きが分からず")).await;
    assert!(!b.logged("reply", "できました"));
    assert!(b.last_user_text().contains("［失敗］"), "{}", b.last_user_text());
    b.rig.drone.shutdown().await;
}
