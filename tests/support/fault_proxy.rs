//! 隔离宿主专用：按 RPC v9 回调 ID 在设置或交还成功时丢弃一次回执。
use gateway_plugin_sdk::{
    FrameHeader,
    call::key_budgets::{SET_WINDOW, SetKeyBudgetWindowRequest, WindowPeriod},
};
use serde::Deserialize;
use std::{
    fs::OpenOptions,
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
struct Config {
    binary: String,
    marker: String,
    stage: Stage,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Set,
    Release,
}

fn frame(reader: &mut impl Read) -> std::io::Result<(FrameHeader, Vec<u8>)> {
    let mut header = [0u8; 12];
    reader.read_exact(&mut header)?;
    let metadata = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
    let payload = u64::from_be_bytes(header[4..].try_into().unwrap()) as usize;
    if metadata > 65536 || payload > 32 * 1024 * 1024 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; metadata + payload];
    reader.read_exact(&mut bytes)?;
    let value = serde_json::from_slice(&bytes[..metadata])?;
    let mut raw = header.to_vec();
    raw.extend(bytes);
    Ok((value, raw))
}
fn target(header: &FrameHeader, raw: &[u8], stage: &Stage) -> Option<u64> {
    let FrameHeader::Callback {
        id,
        method,
        data_bytes,
        ..
    } = header
    else {
        return None;
    };
    if method != SET_WINDOW {
        return None;
    }
    let header_len = u32::from_be_bytes(raw[..4].try_into().ok()?) as usize;
    // 回调的参数段是 {}，窗口请求在参数之后的二进制正文中。
    let body = raw.get((12 + header_len).checked_add(*data_bytes)?..)?;
    let req: SetKeyBudgetWindowRequest = serde_json::from_slice(body).ok()?;
    (req.period == WindowPeriod::Weekly && req.window.is_some() == matches!(stage, Stage::Set))
        .then_some(*id)
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config: Config =
        serde_json::from_slice(&std::fs::read("/app/.runtime/data/follow-fault.json")?)?;
    let mut child = Command::new(config.binary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let callback = Arc::new(Mutex::new(None));
    let observed = callback.clone();
    std::thread::spawn(move || {
        let mut source = std::io::stdin().lock();
        while let Ok((header, raw)) = frame(&mut source) {
            if let FrameHeader::Result { id, .. } = header
                && Some(id) == *observed.lock().unwrap()
                && OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&config.marker)
                    .is_ok()
            {
                let _ = child.kill();
                std::process::exit(99);
            }
            if input.write_all(&raw).and_then(|()| input.flush()).is_err() {
                break;
            }
        }
    });
    let mut dest = std::io::stdout().lock();
    while let Ok((header, raw)) = frame(&mut output) {
        if let Some(id) = target(&header, &raw, &config.stage) {
            *callback.lock().unwrap() = Some(id);
        }
        dest.write_all(&raw)?;
        dest.flush()?;
    }
    Ok(())
}

#[tokio::test]
async fn matches_only_the_selected_stage_in_sdk_v9_frames() {
    use gateway_plugin_sdk::{Frame, Message, client::write_frame};
    for (window, stage, other) in [
        (
            serde_json::json!({"starts_at_us":1,"ends_at_us":2}),
            Stage::Set,
            Stage::Release,
        ),
        (serde_json::Value::Null, Stage::Release, Stage::Set),
    ] {
        let payload=serde_json::to_vec(&serde_json::json!({"client_key_id":"demo","period":"weekly","expected_revision":3,"window":window})).unwrap();
        let msg = Frame {
            message: Message::Callback {
                id: 42,
                parent_id: 1,
                method: SET_WINDOW.into(),
                params: serde_json::json!({}),
            },
            payload,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &msg).await.unwrap();
        let (header, raw) = frame(&mut bytes.as_slice()).unwrap();
        assert_eq!(raw, bytes);
        assert_eq!(target(&header, &raw, &stage), Some(42));
        assert_eq!(target(&header, &raw, &other), None);
    }
}
