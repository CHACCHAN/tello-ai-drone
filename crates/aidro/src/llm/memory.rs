//! 会話の記憶と、前回の実行結果。
//!
//! 決まりは docs/behavior.md の「会話の記憶」。直近 4 往復（user は指示の文だけ、assistant は確かめた後の
//! {"thought", "reply", "commands"}。画像は入れない）。接続の番号が変わったら、記憶と前回の結果を空にする。
//! 入れない物: look の答え・操作の後の確かめ・探し直し・止めるかの判断（確かめのやり取りを入れると、
//! ふつうの指示にも空の commands で答える癖がうつった。2026-12-04、「1 メートル前に進んで」に空で答えた）。

use std::collections::VecDeque;

use serde::Serialize;

/// 覚える往復の数（Python 版の history_turns）
pub const HISTORY_TURNS: usize = 4;

/// 1 往復。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    /// 指示の文だけ（状態の文と画像は入れない）
    pub user: String,
    /// 確かめた後の {"thought", "reply", "commands"}（JSON の文）
    pub assistant: String,
}

#[derive(Debug, Default)]
pub(super) struct Memory {
    session: Option<u64>,
    turns: VecDeque<Turn>,
    last_outcome: Option<String>,
}

impl Memory {
    /// 接続の番号が前と違えば、記憶と前回の結果を空にする（会話は、つないでから途絶えるまでの間だけ保つ）。
    pub fn follow(&mut self, session: u64) {
        if self.session == Some(session) {
            return;
        }
        if !self.turns.is_empty() || self.last_outcome.is_some() {
            tracing::info!("接続が変わったため、LLM の会話の記憶を空にしました（{} 往復）", self.turns.len());
        }
        self.turns.clear();
        self.last_outcome = None;
        self.session = Some(session);
    }

    pub fn turns(&self) -> Vec<Turn> {
        self.turns.iter().cloned().collect()
    }

    pub fn last_outcome(&self) -> Option<String> {
        self.last_outcome.clone()
    }

    pub fn remember(&mut self, user: &str, assistant: String) {
        if self.turns.len() == HISTORY_TURNS {
            self.turns.pop_front();
        }
        self.turns.push_back(Turn { user: user.to_owned(), assistant });
    }

    pub fn record_outcome(&mut self, summary: String) {
        self.last_outcome = Some(summary);
    }
}

/// 1 つの操作の結果（機体の側が決める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    /// 実行した
    Ok,
    /// 条件が合わず送らなかった（未接続・飛行中でない・数の上限を超えた など）
    Skipped,
    /// 形や値が使えなかった
    Rejected,
    /// 停止・緊急操作で取り消した
    Aborted,
    /// 送ったが失敗した、または安全の条件で断った
    Error,
}

impl StepStatus {
    pub fn ja(self) -> &'static str {
        match self {
            Self::Ok => "成功",
            Self::Skipped => "スキップ",
            Self::Rejected => "却下",
            Self::Aborted => "キャンセル",
            Self::Error => "失敗",
        }
    }
}

/// 前回の実行結果の 1 件。
#[derive(Debug, Clone, Copy)]
pub struct Outcome<'a> {
    /// 操作の名前（「離陸」「目標へ接近（赤い箱）」など。Command::label）
    pub label: &'a str,
    pub status: StepStatus,
    pub note: &'a str,
    /// 接近・追従を、成功でも始めなかった（すでに手前など）。訳を LLM が確かめで使うので、注記を付ける
    pub target_not_started: bool,
}

/// 「離陸=成功、目標へ接近（赤い箱）=成功」の形の 1 行（次の指示の状態の文の「前回の指示の実行結果」に入れる）。
/// 成功以外と、始めなかった接近・追従は、注記を括弧で付ける。結果が無ければ「コマンドなし」。
pub fn summarize<'a>(outcomes: impl IntoIterator<Item = Outcome<'a>>) -> String {
    let parts: Vec<String> = outcomes
        .into_iter()
        .map(|o| {
            let mut text = format!("{}={}", o.label, o.status.ja());
            if !o.note.is_empty() && (o.status != StepStatus::Ok || o.target_not_started) {
                text.push_str(&format!("（{}）", o.note));
            }
            text
        })
        .collect();
    if parts.is_empty() { "コマンドなし".to_owned() } else { parts.join("、") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_four_turns_and_clears_on_a_new_session() {
        let mut m = Memory::default();
        m.follow(1);
        for i in 0..6 {
            m.remember(&format!("指示 {i}"), format!("返事 {i}"));
        }
        let turns = m.turns();
        assert_eq!(turns.len(), HISTORY_TURNS);
        assert_eq!(turns[0].user, "指示 2");
        assert_eq!(turns[3].assistant, "返事 5");
        m.record_outcome("離陸=成功".into());

        m.follow(1);
        assert_eq!(m.turns().len(), HISTORY_TURNS, "同じ接続なら残す");
        assert_eq!(m.last_outcome().as_deref(), Some("離陸=成功"));

        m.follow(2);
        assert!(m.turns().is_empty());
        assert_eq!(m.last_outcome(), None);
    }

    #[test]
    fn summary_line() {
        let ok = |label| Outcome { label, status: StepStatus::Ok, note: "移動なし", target_not_started: false };
        assert_eq!(summarize([]), "コマンドなし");
        assert_eq!(summarize([ok("離陸"), ok("目標へ接近（赤い箱）")]), "離陸=成功、目標へ接近（赤い箱）=成功");
        let skipped = Outcome {
            label: "前進 50cm",
            status: StepStatus::Skipped,
            note: "未接続のため実行しません（シミュレーション）",
            target_not_started: false,
        };
        let near = Outcome {
            label: "目標へ接近（椅子）",
            status: StepStatus::Ok,
            note: "目標の枠が停止ラインより大きいため、接近しませんでした",
            target_not_started: true,
        };
        assert_eq!(
            summarize([skipped, near]),
            "前進 50cm=スキップ（未接続のため実行しません（シミュレーション））、\
             目標へ接近（椅子）=成功（目標の枠が停止ラインより大きいため、接近しませんでした）"
        );
        let error = Outcome { label: "着陸", status: StepStatus::Error, note: "", target_not_started: false };
        assert_eq!(summarize([error]), "着陸=失敗");
    }
}
