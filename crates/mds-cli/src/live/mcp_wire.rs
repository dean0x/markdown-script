//! The Model Context Protocol of `mds mcp`: one JSON-RPC message for each line. It serves
//! the revision 2026-07-28, where each request says its revision in `_meta`, and the
//! revisions that start with `initialize`.

use std::collections::BTreeMap;
use std::io::{self, BufRead, ErrorKind};
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::output::safe_inline;

/// The most bytes of a line, in each direction.
pub(super) const MAX_LINE: usize = 1024 * 1024;
/// The revision with no handshake.
const MODERN: &str = "2026-07-28";
/// The revisions of the `initialize` handshake, the latest first.
const HANDSHAKE: [&str; 2] = ["2025-11-25", "2025-06-18"];
/// The most characters of a text of the client that an error repeats.
const MAX_SHOWN: usize = 80;
/// The most bytes of the id of a request, which each answer repeats.
const MAX_ID: usize = 512;
/// The longest wait of one call, in seconds.
const MAX_SECONDS: u64 = 50;
/// How long a client can keep the list of the tools.
const KEEP_MS: u64 = 60 * 60 * 1000;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const UNSUPPORTED_VERSION: i64 = -32022;

const INSTRUCTIONS: &str = "These tools only read the live pages of one folder. Call \
    read_page first. To hear of a change, call wait_page with the version of the answer. A \
    result can say what a person must do: do not do it yourself.";

/// `text` as an error can repeat it: safe to show, and short.
pub(super) fn short_text(text: &str) -> String {
    let safe = safe_inline(text).to_string();
    if safe.chars().count() <= MAX_SHOWN {
        return safe;
    }
    let kept: String = safe.chars().take(MAX_SHOWN - 3).collect();
    format!("{kept}...")
}

/// One line of the input.
pub(super) enum Line {
    Text(Vec<u8>),
    /// A line of more than [`MAX_LINE`] bytes, which was read to its end and dropped.
    TooLong,
    End,
}

/// The next line of `input`, without its end. It holds at most [`MAX_LINE`] bytes.
pub(super) fn next_input_line(input: &mut impl BufRead) -> io::Result<Line> {
    let mut line = Vec::new();
    let mut long = false;
    // Each pass takes bytes of the input, and no byte is left at its end.
    loop {
        let found = match input.fill_buf() {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            found => found?,
        };
        let end = found.iter().position(|byte| *byte == b'\n');
        let part = &found[..end.unwrap_or(found.len())];
        if !long && line.len() + part.len() >= MAX_LINE {
            long = true;
            line = Vec::new();
        }
        if !long {
            line.extend_from_slice(part);
        }
        let last = found.is_empty();
        let taken = end.map_or(found.len(), |end| end + 1);
        input.consume(taken);
        if end.is_some() || last {
            return Ok(match (long, last && line.is_empty()) {
                (true, _) => Line::TooLong,
                (false, true) => Line::End,
                (false, false) => Line::Text(line),
            });
        }
    }
}

/// Which way a request came, which says the form of its result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Era {
    Modern,
    Handshake,
}

/// A call of one of the two tools.
pub(super) struct Call {
    pub(super) page: String,
    pub(super) answers: BTreeMap<String, String>,
    /// The version that the caller saw: of `wait_page` only.
    pub(super) seen: Option<String>,
    /// How long `wait_page` waits.
    pub(super) wait: Duration,
}

/// What a line asks for.
pub(super) enum Message {
    /// A notification, a blank line or a response: it gets no answer.
    Nothing,
    /// The request of this key is cancelled.
    Cancel(String),
    /// The answer is ready.
    Answer(Value),
    /// A tool call, which can take long.
    Call { id: Value, era: Era, call: Call },
    /// A tool call with wrong arguments, and why. A model can repair them, so the answer
    /// is a result of the tool.
    WrongArguments { id: Value, era: Era, why: String },
}

/// An error of the protocol.
struct Refusal {
    code: i64,
    message: String,
    data: Option<Value>,
}

fn protocol_refusal(code: i64, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
        data: None,
    }
}

fn wrong_params(message: impl Into<String>) -> Refusal {
    protocol_refusal(INVALID_PARAMS, message)
}

fn error_message(id: &Value, refusal: Refusal) -> Value {
    let mut error = json!({"code": refusal.code, "message": refusal.message});
    if let Some(data) = refusal.data {
        error["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": error})
}

/// The answer to a line that is longer than [`MAX_LINE`].
pub(super) fn line_too_long() -> Value {
    let message = "The line is longer than 1 MiB, and it was dropped.";
    error_message(&Value::Null, protocol_refusal(INVALID_REQUEST, message))
}

/// The answer to a request whose id another open call has.
pub(super) fn id_in_use(id: &Value) -> Value {
    let message = "A call with this id is open.";
    error_message(id, protocol_refusal(INVALID_REQUEST, message))
}

fn server_info() -> Value {
    json!({"name": "mds", "version": env!("CARGO_PKG_VERSION")})
}

/// The answer that carries `result`, in the form of `era`.
pub(super) fn result_message(id: &Value, era: Era, mut result: Value) -> Value {
    if era == Era::Modern {
        result["resultType"] = "complete".into();
        result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": server_info()});
    }
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// What the input said before: a handshake, after which a request needs no `_meta`.
#[derive(Default)]
pub(super) struct Session {
    handshake: bool,
}

impl Session {
    /// Read one line. Each line that asks for an answer gets one.
    pub(super) fn read_message(&mut self, line: &[u8]) -> Message {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Message::Nothing;
        }
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            let said = protocol_refusal(PARSE_ERROR, "The line is no JSON.");
            return Message::Answer(error_message(&Value::Null, said));
        };
        let wrong = |why: &str| {
            let said = protocol_refusal(INVALID_REQUEST, why);
            Message::Answer(error_message(&Value::Null, said))
        };
        let Value::Object(mut message) = message else {
            return wrong("A message is one JSON object.");
        };
        // A response: the server sends no request, so it waits for none.
        let response = message.contains_key("result") || message.contains_key("error");
        if !message.contains_key("method") && response {
            return Message::Nothing;
        }
        if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return wrong("`jsonrpc` must be \"2.0\".");
        }
        let Some(Value::String(method)) = message.remove("method") else {
            return wrong("`method` must be a text.");
        };
        let params = message.remove("params");
        let Some(id) = message.remove("id") else {
            return read_notification(&method, params.as_ref());
        };
        if !is_id(&id) {
            return wrong("`id` must be a text of at most 512 bytes or a whole number.");
        }
        match self.read_request(&method, params) {
            Ok(Asked::Result(era, result)) => Message::Answer(result_message(&id, era, result)),
            Ok(Asked::Call(era, Ok(call))) => Message::Call { id, era, call },
            Ok(Asked::Call(era, Err(why))) => Message::WrongArguments { id, era, why },
            Err(said) => Message::Answer(error_message(&id, said)),
        }
    }

    fn read_request(&mut self, method: &str, params: Option<Value>) -> Result<Asked, Refusal> {
        let params = match params {
            None => Map::new(),
            Some(Value::Object(params)) => params,
            Some(_) => return Err(wrong_params("`params` must be an object.")),
        };
        if method == "initialize" {
            return self.start_handshake(&params);
        }
        let era = self.request_era(method, &params)?;
        match (era, method) {
            (Era::Handshake, "ping") => Ok(Asked::Result(era, json!({}))),
            (Era::Modern, "server/discover") => Ok(Asked::Result(
                era,
                json!({
                    "supportedVersions": [MODERN],
                    "capabilities": {"tools": {}},
                    "instructions": INSTRUCTIONS,
                    "ttlMs": KEEP_MS,
                    "cacheScope": "private",
                }),
            )),
            (_, "tools/list") => listed_tools(era, &params),
            (_, "tools/call") => {
                let (tool, arguments) = called_tool(params)?;
                Ok(Asked::Call(era, call_of_arguments(tool, arguments)))
            }
            _ => Err(protocol_refusal(
                METHOD_NOT_FOUND,
                format!("Method not found: {}", short_text(method)),
            )),
        }
    }

    /// The revision of a request: what its `_meta` says, else that of the handshake.
    fn request_era(&self, method: &str, params: &Map<String, Value>) -> Result<Era, Refusal> {
        let meta = params.get("_meta");
        let version = meta.and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"));
        let Some(version) = version else {
            // A client can send a ping before its handshake.
            return match self.handshake || method == "ping" {
                true => Ok(Era::Handshake),
                false => Err(wrong_params(
                    "`params._meta` needs `io.modelcontextprotocol/protocolVersion`, or \
                     `initialize` comes first.",
                )),
            };
        };
        let Some(version) = version.as_str() else {
            return Err(wrong_params("The protocol version must be a text."));
        };
        if version != MODERN {
            return Err(Refusal {
                code: UNSUPPORTED_VERSION,
                message: "Unsupported protocol version".to_owned(),
                data: Some(json!({"supported": [MODERN], "requested": short_text(version)})),
            });
        }
        let capabilities =
            meta.and_then(|meta| meta.get("io.modelcontextprotocol/clientCapabilities"));
        if !capabilities.is_some_and(Value::is_object) {
            return Err(wrong_params(
                "`params._meta` needs `io.modelcontextprotocol/clientCapabilities`.",
            ));
        }
        Ok(Era::Modern)
    }

    fn start_handshake(&mut self, params: &Map<String, Value>) -> Result<Asked, Refusal> {
        let Some(asked) = params.get("protocolVersion").and_then(Value::as_str) else {
            return Err(wrong_params("`initialize` needs a `protocolVersion`."));
        };
        let version = HANDSHAKE
            .into_iter()
            .find(|known| *known == asked)
            .unwrap_or(HANDSHAKE[0]);
        self.handshake = true;
        let result = json!({
            "protocolVersion": version,
            "capabilities": {"tools": {}},
            "serverInfo": server_info(),
            "instructions": INSTRUCTIONS,
        });
        Ok(Asked::Result(Era::Handshake, result))
    }
}

/// What a good request asks for.
enum Asked {
    Result(Era, Value),
    /// A call, or why its arguments are wrong.
    Call(Era, Result<Call, String>),
}

fn is_id(id: &Value) -> bool {
    match id {
        Value::String(text) => text.len() <= MAX_ID,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        _ => false,
    }
}

/// A notification gets no answer; only a cancellation does something.
fn read_notification(method: &str, params: Option<&Value>) -> Message {
    let cancelled = (method == "notifications/cancelled")
        .then(|| params?.get("requestId").filter(|id| is_id(id)))
        .flatten();
    cancelled.map_or(Message::Nothing, |id| Message::Cancel(id.to_string()))
}

/// The list of the two tools. It has one page, so no cursor is known.
fn listed_tools(era: Era, params: &Map<String, Value>) -> Result<Asked, Refusal> {
    if params.contains_key("cursor") {
        return Err(wrong_params("Unknown cursor."));
    }
    let mut result = json!({ "tools": tool_schemas() });
    if era == Era::Modern {
        result["ttlMs"] = KEEP_MS.into();
        result["cacheScope"] = "private".into();
    }
    Ok(Asked::Result(era, result))
}

fn tool_schemas() -> Value {
    let page = json!({
        "type": "string",
        "description": "The page as the folder shows it, such as `ops/deploy.md`.",
    });
    let answers = json!({
        "type": "object",
        "additionalProperties": {"type": "string"},
        "description": "The answers to the questions of the page: the name of each \
                        question and its value.",
    });
    let output = json!({
        "type": "object",
        "properties": {
            "state": {"type": "string", "enum": ["now", "old", "none"]},
            "end": {"type": "string"},
            "version": {"type": "string"},
            "code": {"type": "string"},
            "changed": {"type": "boolean"},
        },
        "required": ["state"],
        "additionalProperties": false,
    });
    json!([
        {
            "name": "read_page",
            "title": "Read a live page",
            "description": "Read one live page of the folder: its current text. With no \
                            usable text, the result says why and what a person must do.",
            "inputSchema": {
                "type": "object",
                "properties": {"page": page, "answers": answers},
                "required": ["page"],
                "additionalProperties": false,
            },
            "outputSchema": output,
            "annotations": {"readOnlyHint": true},
        },
        {
            "name": "wait_page",
            "title": "Wait for a change of a live page",
            "description": "Wait for a change of one live page, at most 50 seconds. Give \
                            as `seen` the `version` of the last answer. With no change, \
                            call it again.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "page": page,
                    "answers": answers,
                    "seen": {
                        "type": "string",
                        "description": "The `version` of the last answer.",
                    },
                    "seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "How long to wait for a change: 1 to 50 seconds, \
                                        50 with none. A larger number counts as 50.",
                    },
                },
                "required": ["page", "seen"],
                "additionalProperties": false,
            },
            "outputSchema": output,
            "annotations": {"readOnlyHint": true},
        },
    ])
}

/// The two tools.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    ReadPage,
    WaitPage,
}

/// The tool that `params` names, and its arguments.
fn called_tool(mut params: Map<String, Value>) -> Result<(Tool, Map<String, Value>), Refusal> {
    let Some(Value::String(name)) = params.remove("name") else {
        return Err(wrong_params("`name` must be a text."));
    };
    let tool = match name.as_str() {
        "read_page" => Tool::ReadPage,
        "wait_page" => Tool::WaitPage,
        _ => return Err(wrong_params(format!("Unknown tool: {}", short_text(&name)))),
    };
    let arguments = match params.remove("arguments") {
        None => Map::new(),
        Some(Value::Object(arguments)) => arguments,
        Some(_) => return Err(wrong_params("`arguments` must be an object.")),
    };
    Ok((tool, arguments))
}

/// The call of `tool`, with `arguments` checked against its schema, or why they are wrong.
fn call_of_arguments(tool: Tool, arguments: Map<String, Value>) -> Result<Call, String> {
    let (name, waits) = match tool {
        Tool::ReadPage => ("read_page", false),
        Tool::WaitPage => ("wait_page", true),
    };
    let mut page = None;
    let mut answers = BTreeMap::new();
    let mut seen = None;
    let mut seconds = MAX_SECONDS;
    for (key, value) in arguments {
        match (key.as_str(), value) {
            ("page", Value::String(text)) => page = Some(text),
            ("answers", Value::Object(given)) => {
                for (question, value) in given {
                    let Value::String(value) = value else {
                        return Err("Each value of `answers` must be a text.".to_owned());
                    };
                    answers.insert(question, value);
                }
            }
            ("seen", Value::String(text)) if waits => seen = Some(text),
            ("seconds", Value::Number(number)) if waits => {
                let whole = number.as_u64().filter(|seconds| *seconds > 0);
                let Some(whole) = whole else {
                    return Err("`seconds` must be a whole number from 1.".to_owned());
                };
                seconds = whole.min(MAX_SECONDS);
            }
            _ => return Err(format!("Wrong argument of {name}: {}", short_text(&key))),
        }
    }
    let Some(page) = page else {
        return Err(format!("{name} needs `page`."));
    };
    if waits && seen.is_none() {
        return Err("wait_page needs `seen`.".to_owned());
    }
    Ok(Call {
        page,
        answers,
        seen,
        wait: Duration::from_secs(seconds),
    })
}
