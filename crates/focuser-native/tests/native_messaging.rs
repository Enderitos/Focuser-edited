use std::io::Write;
use std::process::{Command, Stdio};

const PING: &[u8] = br#"{"msg_type":"Ping","payload":null}"#;

fn run_host(frames: &[&[u8]], close_stdout: bool) -> Vec<u8> {
    let dir = std::env::temp_dir().join(focuser_common::types::new_id().to_string());
    std::fs::create_dir(&dir).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_focuser-native"))
        .env("XDG_RUNTIME_DIR", &dir)
        .env("XDG_DATA_HOME", &dir)
        .env("APPDATA", &dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    if close_stdout {
        drop(child.stdout.take());
    }
    {
        let mut stdin = child.stdin.take().unwrap();
        for frame in frames {
            stdin.write_all(frame).unwrap();
        }
    }
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    std::fs::remove_dir_all(dir).unwrap();
    result.stdout
}

fn replies(mut bytes: &[u8]) -> Vec<serde_json::Value> {
    let mut messages = Vec::new();
    while !bytes.is_empty() {
        let (length, rest) = bytes.split_at(4);
        let end = u32::from_le_bytes(length.try_into().unwrap()) as usize;
        let (message, next) = rest.split_at(end);
        messages.push(serde_json::from_slice(message).unwrap());
        bytes = next;
    }
    messages
}

#[test]
fn original_length_prefixed_ping_survives_native_host_reconnection() {
    let length = (PING.len() as u32).to_le_bytes();
    for _ in 0..2 {
        let output = run_host(&[&length[..2], &length[2..], &PING[..8], &PING[8..]], false);
        assert_eq!(
            replies(&output),
            [serde_json::json!({"msg_type":"Pong","payload":null})]
        );
    }
}

#[test]
fn malformed_json_recovers_at_the_next_frame_but_truncated_or_oversized_frames_close() {
    let length = (PING.len() as u32).to_le_bytes();
    let output = run_host(&[&1u32.to_le_bytes(), b"{", &length, PING], false);
    let messages = replies(&output);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["msg_type"], "Error");
    assert_eq!(messages[1]["msg_type"], "Pong");
    assert!(run_host(&[&length, &PING[..8]], false).is_empty());
    assert!(run_host(&[&(1024u32 * 1024 + 1).to_le_bytes()], false).is_empty());
}

#[test]
fn a_broken_stdout_pipe_allows_a_fresh_host_connection() {
    let length = (PING.len() as u32).to_le_bytes();
    run_host(&[&length, PING], true);
    assert_eq!(
        replies(&run_host(&[&length, PING], false))[0]["msg_type"],
        "Pong"
    );
}
