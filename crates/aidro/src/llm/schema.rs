//! CLI（claude・codex・agy）に渡す、返事の JSON スキーマ。
//!
//! 3 つの CLI で同じ物を使う。codex は「strict」で送るので、どのオブジェクトも additionalProperties: false で、
//! properties の全部を required に並べる。使わない引数は null を許す（"type": [..., "null"]）。
//! API（"api"）は json_object の形だけを頼み、スキーマは使わない（プロンプトとコードの確かめで足りる）。
//! どれでも、返事はコードでもう一度確かめる（plan.rs）。スキーマは形をそろえるためで、安全はコードが守る。

use std::sync::LazyLock;

use serde_json::{Value, json};

use super::plan::{ACTIONS, DIRECTIONS, FLIP_VALUES};

/// 計画（look・thought・reply・commands）。
pub static PLAN: LazyLock<Value> = LazyLock::new(|| {
    let int = json!({"type": ["integer", "null"]});
    let text = json!({"type": ["string", "null"]});
    let mut directions: Vec<Value> = DIRECTIONS.iter().map(|(name, _)| json!(name)).collect();
    directions.push(Value::Null);
    let mut flips: Vec<Value> = FLIP_VALUES.iter().map(|v| json!(v)).collect();
    flips.push(Value::Null);
    let command = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action", "direction", "amount", "value", "label", "query", "ymin", "xmin", "ymax", "xmax"],
        "properties": {
            "action": {"type": "string", "enum": ACTIONS},
            "direction": {"type": ["string", "null"], "enum": directions},
            "amount": int,
            "value": {"type": ["string", "null"], "enum": flips},
            "label": text,
            "query": text,
            "ymin": int,
            "xmin": int,
            "ymax": int,
            "xmax": int,
        },
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["look", "thought", "reply", "commands"],
        "properties": {
            "look": {"type": "boolean"},
            "thought": {"type": "string"},
            "reply": {"type": "string"},
            "commands": {"type": "array", "items": command},
        },
    })
});

/// 目標の探し直し（found と枠）。
pub static LOCATE: LazyLock<Value> = LazyLock::new(|| {
    let int = json!({"type": ["integer", "null"]});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["found", "ymin", "xmin", "ymax", "xmax"],
        "properties": {"found": {"type": "boolean"}, "ymin": int, "xmin": int, "ymax": int, "xmax": int},
    })
});

/// 止めてほしい発話か（stop と reply）。
pub static STOP: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["stop", "reply"],
        "properties": {"stop": {"type": "boolean"}, "reply": {"type": "string"}},
    })
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::plan;

    /// strict の決まり: どのオブジェクトも、知らないキーを許さず、全部のキーが required。
    fn assert_strict(v: &Value, path: &str) {
        match v {
            Value::Object(map) => {
                if map.get("type").and_then(Value::as_str) == Some("object") {
                    assert_eq!(map.get("additionalProperties"), Some(&json!(false)), "{path}");
                    let props: Vec<&str> = map["properties"].as_object().unwrap().keys().map(String::as_str).collect();
                    let mut required: Vec<&str> =
                        map["required"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
                    let mut sorted = props.clone();
                    sorted.sort_unstable();
                    required.sort_unstable();
                    assert_eq!(sorted, required, "{path}");
                }
                for (k, child) in map {
                    assert_strict(child, &format!("{path}/{k}"));
                }
            }
            Value::Array(items) => items.iter().for_each(|i| assert_strict(i, path)),
            _ => {}
        }
    }

    #[test]
    fn schemas_are_strict() {
        assert_strict(&PLAN, "plan");
        assert_strict(&LOCATE, "locate");
        assert_strict(&STOP, "stop");
    }

    #[test]
    fn a_reply_in_the_schema_shape_reads_back() {
        // スキーマどおり（使わない引数は null）の返事が、そのまま読める
        let reply = json!({"look": false, "thought": "t", "reply": "r", "commands": [
            {"action": "approach_target", "direction": null, "amount": null, "value": null, "label": "段ボール箱",
             "query": "cardboard box", "ymin": 500, "xmin": 800, "ymax": 700, "xmax": 970},
            {"action": "takeoff", "direction": null, "amount": null, "value": null, "label": null, "query": null,
             "ymin": null, "xmin": null, "ymax": null, "xmax": null},
        ]});
        let parsed = plan::parse(&reply).unwrap().plan;
        assert_eq!(parsed.commands.len(), 2);
        assert!(parsed.rejected.is_empty(), "{:?}", parsed.rejected);
        assert_eq!(parsed.commands[0].command.label(), "目標へ接近（段ボール箱）");
    }
}
