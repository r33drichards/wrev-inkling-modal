use anyhow::{Context, Result, bail};
#[cfg(not(all(target_os = "wasi", target_env = "p2")))]
pub use reqwest::blocking::Client;
#[cfg(all(target_os = "wasi", target_env = "p2"))]
pub type Client = std::time::Duration;
use serde_json::{Value, json};
#[cfg(any(test, not(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))))]
use std::io::BufRead;
#[cfg(not(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio")))]
use std::io::BufReader;

#[cfg(not(all(target_os = "wasi", target_env = "p2")))]
pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(crate::config::model_timeout()?)
        .build()?)
}

#[cfg(all(target_os = "wasi", target_env = "p2"))]
pub fn client() -> Result<Client> {
    crate::config::model_timeout()
}

#[cfg(not(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio")))]
pub fn models(token: &str) -> Result<Vec<Value>> {
    #[cfg(not(all(target_os = "wasi", target_env = "p2")))]
    let response = client()?
        .get("https://api.openai.com/v1/models")
        .bearer_auth(token)
        .send()?
        .error_for_status()?;
    #[cfg(not(all(target_os = "wasi", target_env = "p2")))]
    let value: Value = response.json()?;
    #[cfg(all(target_os = "wasi", target_env = "p2", not(feature = "mwrev-host-stdio")))]
    let value: Value = serde_json::from_reader(BufReader::new(crate::wasi_http::request(
        wasi::http::types::Method::Get,
        "api.openai.com",
        "/v1/models",
        token,
        None,
        client()?,
    )?))?;
    Ok(value["models"]
        .as_array()
        .context("Missing models catalog")?
        .iter()
        .filter(|m| m["visibility"] == "list")
        .cloned()
        .collect())
}

#[cfg(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))]
pub fn models(_token: &str) -> Result<Vec<Value>> {
    bail!("Model discovery is not available in the host-stdio build");
}

#[cfg(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))]
pub fn host_stdio() -> bool {
    std::env::var("WREV_MODEL_TRANSPORT").as_deref() == Ok("host-stdio")
}

#[cfg(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))]
pub fn write_host_frame(frame: &Value) -> Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, frame)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

#[cfg(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))]
fn prompt_host(body: Value) -> Result<Vec<Value>> {
    use std::io::BufRead;
    write_host_frame(&json!({"type": "model.request", "body": body}))?;
    let mut line = Vec::new();
    std::io::stdin().lock().read_until(b'\n', &mut line)?;
    anyhow::ensure!(line.ends_with(b"\n"), "Missing or incomplete model reply");
    let value: Value = serde_json::from_slice(&line).context("Invalid host model reply")?;
    anyhow::ensure!(value["type"] == "model.response", "Host model call failed");
    value["output"].as_array().cloned().context("Host model reply missing output")
}

/// The shared prompt-cache identity for review requests: one key per model
/// and static-prefix version. Bump the version whenever the static prefix
/// changes shape.
fn cache_key(model: &str) -> String {
    format!("wrev-review-v1:{model}")
}

/// Build the Responses request body.
///
/// The review instructions lead the input as a developer message so they head
/// the cacheable prefix: the top-level `instructions` field is appended after
/// the input on current models and is billed uncached on every request.
/// Everything ahead of the first tool result (these instructions, the tool
/// definitions, and the caller's constant first message) is byte-identical
/// across reviews, and `prompt_cache_key` pins requests with the same prefix
/// to the same cache so the shared prefix is read back instead of re-billed.
/// The structured-output contract for review answers, mirroring the
/// output section of review_prompt.md and the shape parse_findings
/// accepts: a JSON object whose `findings` array holds one object per
/// finding. Backends that honor structured outputs (OpenAI, vLLM)
/// constrain generation to this schema, so the final message is valid
/// by construction instead of by prompt discipline alone. Tool calls
/// are function-call items, not text, so the agent loop is unaffected;
/// the constraint binds the message the reviewer ends with.
fn findings_format() -> Value {
    json!({"type": "json_schema", "name": "review_findings", "strict": true,
        "schema": {"type": "object", "additionalProperties": false,
            "required": ["findings"],
            "properties": {"findings": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["file", "start_line", "end_line", "message"],
                "properties": {
                    "file": {"type": "string"},
                    "start_line": {"type": "integer"},
                    "end_line": {"type": "integer"},
                    "message": {"type": "string"}}}}}}})
}

fn request_body(
    model: &str,
    messages: &[Value],
    tools: &[Value],
    instructions: &str,
) -> Result<Value> {
    let mut input = Vec::with_capacity(messages.len() + 1);
    input.push(json!({"role": "developer", "content": instructions}));
    input.extend(messages.iter().cloned());
    let mut body = json!({"model": model, "input": input,
        "tools": tools, "store": false, "stream": true,
        "include": ["reasoning.encrypted_content"],
        "text": {"format": findings_format()},
        "prompt_cache_key": cache_key(model)});
    if let Some(retention) = crate::config::prompt_cache_retention()? {
        body["prompt_cache_retention"] = json!(retention);
    }
    Ok(body)
}

pub fn prompt(
    client: &Client,
    token: &str,
    model: &str,
    messages: &[Value],
    tools: &[Value],
    instructions: &str,
) -> Result<Vec<Value>> {
    let body = request_body(model, messages, tools, instructions)?;
    #[cfg(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))]
    {
        let _ = (client, token);
        anyhow::ensure!(host_stdio(), "Host-stdio transport must be explicitly enabled");
        return prompt_host(body);
    }
    #[cfg(not(all(target_os = "wasi", target_env = "p2")))]
    let response = client
        .post("https://api.openai.com/v1/responses")
        .bearer_auth(token)
        // The ChatGPT-token backend derives prompt-cache affinity from the
        // session-id header, and the cache partition follows it: a per-review
        // session id leaves every review cold despite the identical static
        // prefix. Reviews are a batch fan-out over one shared prefix, so the
        // header carries the shared cache key, not a per-review identity.
        // The WASI host path builds its own headers and omits it.
        .header("session-id", cache_key(model))
        .json(&body)
        .send()?
        .error_for_status()?;
    #[cfg(all(target_os = "wasi", target_env = "p2", not(feature = "mwrev-host-stdio")))]
    let response = crate::wasi_http::request(
        wasi::http::types::Method::Post,
        "api.openai.com",
        "/v1/responses",
        token,
        Some(&serde_json::to_vec(&body)?),
        *client,
    )?;
    #[cfg(not(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio")))]
    {
        read_completed(BufReader::new(response))
    }
}

// SSE data can span multiple lines. Only a completed response is a successful turn.
#[cfg(any(test, not(all(target_os = "wasi", target_env = "p2", feature = "mwrev-host-stdio"))))]
fn read_completed(reader: impl BufRead) -> Result<Vec<Value>> {
    let mut data = String::new();
    for line in reader.lines().chain(std::iter::once(Ok(String::new()))) {
        let line = line?;
        if line.is_empty() {
            if data.is_empty() {
                continue;
            }
            let event: Value =
                serde_json::from_str(&data).context("Invalid Responses stream event")?;
            data.clear();
            match event["type"].as_str() {
                Some("response.completed") => {
                    // Token counts are not conversation data; keep them so
                    // prompt-cache behaviour stays measurable per round.
                    let usage = &event["response"]["usage"];
                    if !usage.is_null() {
                        eprintln!(
                            "usage: input_tokens={} cached_tokens={} output_tokens={}",
                            usage["input_tokens"],
                            usage["input_tokens_details"]["cached_tokens"],
                            usage["output_tokens"]
                        );
                    }
                    return Ok(event["response"]["output"]
                        .as_array()
                        .context("Completed response missing output")?
                        .clone());
                }
                Some("response.failed" | "response.incomplete" | "error") => {
                    // Do not print the whole event: it can contain conversation data.
                    let kind = event["type"].as_str().unwrap();
                    let code = event["response"]["error"]["code"]
                        .as_str()
                        .or(event["code"].as_str())
                        .or(event["error"]["code"].as_str())
                        .or(event["error"]["type"].as_str())
                        .or(event["response"]["incomplete_details"]["reason"].as_str())
                        .filter(|code| {
                            code.len() <= 100
                                && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        })
                        .unwrap_or("unknown");
                    bail!("Responses stream ended with {kind} ({code})");
                }
                _ => {}
            }
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    bail!("Stream interrupted before response.completed; not retrying automatically")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_completed_sse() {
        let s = "event: response.completed\ndata: {\ndata: \"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n";
        assert!(read_completed(s.as_bytes()).unwrap().is_empty());
    }
    #[test]
    fn reports_nested_error_codes_without_the_response_body() {
        let data = b"data: {\"type\":\"error\",\"error\":{\"code\":\"subscription_sharing_usage_limit_exceeded\",\"message\":\"private\"}}\n\n";
        let error = read_completed(&data[..]).unwrap_err().to_string();
        assert!(error.contains("subscription_sharing_usage_limit_exceeded"));
        assert!(!error.contains("private"));
    }

    #[test]
    fn request_body_leads_with_cacheable_instructions() {
        let messages = vec![json!({"role": "user", "content": "Review the pull request."})];
        let body = request_body(
            "some-model",
            &messages,
            &[json!({"type": "function", "name": "run_js"})],
            "Review carefully.",
        )
        .unwrap();
        // Instructions are the first input item, not the uncached top-level field.
        assert!(body.get("instructions").is_none());
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][0]["content"], "Review carefully.");
        assert_eq!(body["input"][1]["role"], "user");
        // One stable cache key per model and prefix version. Retention is
        // omitted unless opted in: the ChatGPT-token path rejects the field.
        assert_eq!(body["prompt_cache_key"], "wrev-review-v1:some-model");
        assert!(body.get("prompt_cache_retention").is_none());
    }

    #[test]
    fn request_body_constrains_output_to_the_findings_schema() {
        let body = request_body("some-model", &[], &[], "Review carefully.").unwrap();
        let format = &body["text"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["name"], "review_findings");
        assert_eq!(format["strict"], true);
        let schema = &format["schema"];
        assert_eq!(schema["required"], json!(["findings"]));
        assert_eq!(schema["additionalProperties"], false);
        let item = &schema["properties"]["findings"]["items"];
        assert_eq!(item["required"],
                   json!(["file", "start_line", "end_line", "message"]));
        assert_eq!(item["additionalProperties"], false);
    }

    #[test]
    fn fails_closed_for_interruption_or_incomplete() {
        for s in [
            "",
            "data: {\"type\":\"response.incomplete\"}\n\n",
            "data: {\"type\":\"response.failed\"}\n\n",
        ] {
            assert!(read_completed(s.as_bytes()).is_err());
        }
    }
}
