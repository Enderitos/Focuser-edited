use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn original_length_prefixed_ping_survives_native_host_reconnection() {
    let dir = std::env::temp_dir().join(focuser_common::types::new_id().to_string());
    std::fs::create_dir(&dir).unwrap();
    let ping = br#"{"msg_type":"Ping","payload":null}"#;
    for _ in 0..2 {
        let mut child = Command::new(env!("CARGO_BIN_EXE_focuser-native"))
            .env("XDG_RUNTIME_DIR", &dir)
            .env("XDG_DATA_HOME", &dir)
            .env("APPDATA", &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&(ping.len() as u32).to_le_bytes()).unwrap();
            stdin.write_all(ping).unwrap();
        }
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let (len, message) = result.stdout.split_at(4);
        assert_eq!(
            u32::from_le_bytes(len.try_into().unwrap()) as usize,
            message.len()
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(message).unwrap(),
            serde_json::json!({"msg_type":"Pong","payload":null})
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}
