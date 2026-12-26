//! 运行已核验、已审批的单个脚本。JS 仅用 QuickJS，其他脚本必须在受限 Linux 子进程中执行。
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod native;
use super::*;
use beeftv_providers::plugin_runtime::JsProtocolSandbox;
use std::time::Instant;
use tokio::sync::Semaphore;

static SLOTS: Semaphore = Semaphore::const_new(2);
const LIMIT: usize = 64 << 10;
pub(super) fn supported(path: &str) -> bool {
    match package::interpreter(path) {
        Some("node") => true,
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        Some(kind) => {
            use std::sync::OnceLock;
            static PYTHON: OnceLock<bool> = OnceLock::new();
            static BASH: OnceLock<bool> = OnceLock::new();
            let slot = if kind == "python3" { &PYTHON } else { &BASH };
            *slot.get_or_init(|| native::configured(kind))
        }
        _ => false,
    }
}

fn dispatch(code: String, payload: Value, timeout: u64) -> Value {
    let kind = package::interpreter(payload["path"].as_str().unwrap_or_default());
    if kind == Some("node") {
        return run(code, payload, timeout);
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if let Some(kind) = kind {
        let Ok(args) = serde_json::from_value::<Vec<String>>(payload["args"].clone()) else {
            return failure("技能脚本参数无效");
        };
        let stdin = payload["stdin"].as_str().unwrap_or_default();
        if let Ok(out) = native::run(kind, &code, &args, stdin, timeout) {
            return json!({"exitCode":out.exit,"timedOut":out.timed_out,"cancelled":false,"durationMs":out.duration_ms,
                "stdout":out.stdout,"stderr":out.stderr,"stdoutTruncated":out.stdout_truncated,
                "stderrTruncated":out.stderr_truncated,"outputFiles":[]});
        }
    }
    failure("本机无法建立技能脚本隔离环境，已禁止执行")
}
const PRELUDE: &str = r#"
function runSkill(payload) {
  const text = (part) => typeof part === "string" ? part : JSON.stringify(part);
  const output = {stdout:"", stderr:"", exitCode:0, stdoutTruncated:false, stderrTruncated:false};
  function write(channel,value) {
    const msg = output[channel] + String(value);
    if (msg.length > 65536) output[channel+"Truncated"] = true;
    output[channel] = msg.slice(0,65536);
    return true;
  }
  const consoleApi = Object.freeze({
    log: (...items)=>write("stdout",items.map(text).join(" ")+"\n"),
    info: (...items)=>write("stdout",items.map(text).join(" ")+"\n"),
    warn: (...items)=>write("stderr",items.map(text).join(" ")+"\n"),
    error: (...items)=>write("stderr",items.map(text).join(" ")+"\n")
  });
  const halt = {};
  const processApi = Object.freeze({
    argv: Object.freeze(["quickjs",payload.path,...payload.args]),
    stdin: Object.freeze({read:()=>payload.stdin}),
    stdout: Object.freeze({write:(s)=>write("stdout",s)}),
    stderr: Object.freeze({write:(s)=>write("stderr",s)}),
    exit: (code=0)=>{output.exitCode=Number.isInteger(code)?code:1; throw halt}
  });
  try {
    const result = (function(process,console,stdin,args) {
      "use strict";
"#;
const EPILOGUE: &str = r#"
    })(processApi,consoleApi,payload.stdin,payload.args);
    if (result && typeof result.then === "function") throw new Error("async unavailable");
  } catch (e) { if (e!==halt) throw e; }
  return output;
}
"#;

fn failure(reason: &str) -> Value {
    json!({"exitCode":-1,"timedOut":false,"cancelled":false,"durationMs":0,"stdout":"","stderr":reason,"outputFiles":[]})
}

fn run(code: String, payload: Value, timeout: u64) -> Value {
    let start = Instant::now();
    let script = format!("{PRELUDE}\n{code}\n{EPILOGUE}");
    let output = JsProtocolSandbox::call_function(&script, "runSkill", &payload, timeout);
    let elapsed = start.elapsed().as_millis() as u64;
    let mut result = failure("受限 JavaScript 执行失败，不支持宿主命令、文件、网络或外部模块");
    if let Ok(out) = output {
        result["exitCode"] = json!(out["exitCode"].as_i64().unwrap_or(-1));
        for channel in ["stdout", "stderr"] {
            let text = out[channel].as_str().unwrap_or("");
            let mut len = text.len().min(LIMIT);
            while !text.is_char_boundary(len) {
                len -= 1;
            }
            result[channel] = json!(&text[..len]);
            let key = format!("{channel}Truncated");
            result[&key] = json!(text.len() > len || out[&key] == true);
        }
    } else if elapsed >= timeout {
        result["timedOut"] = json!(true);
        result["stderr"] = json!("技能脚本执行超时");
    }
    result["durationMs"] = json!(elapsed);
    result
}

pub(super) async fn execute(
    db: &Database,
    user: &str,
    claim: scripts::Claim,
) -> Result<Value, AppError> {
    let Some(code) = claim.code else {
        return Ok(claim.proposal);
    };
    let (db, user) = (db.clone(), user.to_owned());
    tokio::spawn(async move {
        let permit = tokio::time::timeout(std::time::Duration::from_secs(5), SLOTS.acquire()).await;
        let proposal = claim.proposal;
        let result = if !matches!(&permit, Ok(Ok(_))) {
            failure("脚本沙箱繁忙，请重新发起提案")
        } else if let Ok(stdin) = crypto::decrypt(db.data_dir(), &claim.sealed)
            && scripts::matches_receipt(&proposal, &stdin, &claim.request_hash)
        {
            let payload =
                json!({"args":proposal["args"],"stdin":stdin,"path":proposal["scriptPath"]});
            let timeout = proposal["timeoutSec"].as_u64().unwrap_or(5).clamp(1, 5) * 1000;
            tokio::task::spawn_blocking(move || dispatch(code, payload, timeout))
                .await
                .unwrap_or_else(|_| failure("技能脚本执行中断"))
        } else {
            failure("技能脚本授权参数不可读取")
        };
        scripts::finish(&db, &user, &proposal, &result, claim.remember)
            .await
            .map_err(error)
    })
    .await
    .map_err(AppError::internal)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn javascript_has_only_supplied_inputs_and_stops_at_limits() {
        let payload = json!({"path":"scripts/report.js","stdin":"示例","args":["a","b"]});
        let safe=run(r#"console.log(process.argv.slice(2).join("-"),stdin,typeof require,typeof fetch,typeof process.env);console.error("notice");"#.into(),payload.clone(),500);
        assert_eq!(safe["exitCode"], 0, "{safe}");
        assert_eq!(safe["stdout"], "a-b 示例 undefined undefined undefined\n");
        assert_eq!(safe["stderr"], "notice\n");
        let denied = run(
            "require('fs').readFileSync('anything');".into(),
            payload.clone(),
            500,
        );
        assert_ne!(denied["exitCode"], 0);
        let large = run(
            "console.log('文'.repeat(50000));".into(),
            payload.clone(),
            500,
        );
        assert_eq!(large["stdoutTruncated"], true);
        assert!(large["stdout"].as_str().unwrap().len() <= LIMIT);
        let timed_out = run("while(true) {}".into(), payload, 80);
        assert_eq!(timed_out["timedOut"], true, "{timed_out}");
    }
}
