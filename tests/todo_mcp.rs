#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

#[test]
fn stdio_tools_only_access_the_configured_todo() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("items.sqlite");
    let bin = env!("CARGO_BIN_EXE_botinuum");
    let seed = Command::new(bin)
        .arg("--db")
        .arg(&db)
        .args([
            "--bot",
            "other",
            "add",
            "--key",
            "private",
            "--title",
            "Other bot",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(seed.status.success());
    let other_id = serde_json::from_slice::<Value>(&seed.stdout).unwrap()["id"].clone();
    let mut child = Command::new(bin)
        .arg("--db")
        .arg(&db)
        .args(["--bot", "review", "todo-mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id, method, params: Value| {
        let v = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(&mut input, "{v}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).expect("a JSON-RPC response")
    };
    assert_eq!(
        rpc(1, "initialize", json!({"protocolVersion":"2025-03-26"}))["result"]["protocolVersion"],
        "2025-03-26"
    );
    let tools = rpc(2, "tools/list", json!({}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 6);
    let list = rpc(3, "tools/call", json!({"name":"list","arguments":{}}));
    assert_eq!(list["result"]["content"][0]["text"], "[]");
    let forbidden = rpc(
        4,
        "tools/call",
        json!({"name":"done","arguments":{"id":other_id}}),
    );
    assert_eq!(forbidden["result"]["isError"], true);
    let override_result = rpc(
        5,
        "tools/call",
        json!({"name":"add","arguments":{"key":"t","title":"T","bot":"other"}}),
    );
    assert_eq!(override_result["result"]["isError"], true);
    let result = rpc(
        6,
        "tools/call",
        json!({"name":"add","arguments":{"key":"t","title":"T"}}),
    );
    let added: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(added["created"], true);
    assert_eq!(
        rpc(
            7,
            "tools/call",
            json!({"name":"done","arguments":{"id":added["id"]}})
        )["result"]["isError"],
        false
    );
    let done = Command::new(bin)
        .arg("--db")
        .arg(&db)
        .args(["--bot", "review", "list", "--state", "done", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&done.stdout).unwrap()[0]["id"],
        added["id"]
    );
    drop(input);
    assert!(child.wait().unwrap().success());
}
