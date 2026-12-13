use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ServiceStatus;

/// Standard Supervisor XML-RPC fault codes.
pub const FAULT_UNKNOWN_METHOD: i32 = 1;
pub const FAULT_INCORRECT_PARAMETERS: i32 = 2;
pub const FAULT_BAD_ARGUMENTS: i32 = 3;
pub const FAULT_BAD_NAME: i32 = 10;
pub const FAULT_BAD_SIGNAL: i32 = 11;
pub const FAULT_NO_FILE: i32 = 20;
pub const FAULT_FAILED: i32 = 30;
pub const FAULT_ABNORMAL_TERMINATION: i32 = 40;
pub const FAULT_SPAWN_ERROR: i32 = 50;
pub const FAULT_ALREADY_STARTED: i32 = 60;
pub const FAULT_NOT_RUNNING: i32 = 70;
pub const FAULT_STILL_RUNNING: i32 = 80;
pub const FAULT_CANT_REREAD: i32 = 90;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorProcessInfo {
    pub name: String,
    pub group: String,
    pub full_name: String,
    pub state: i32,
    pub statename: String,
    pub pid: u32,
    pub start: i64,
    pub stop: i64,
    pub now: i64,
    pub uptime_secs: Option<u64>,
    pub exitstatus: i32,
    pub spawnerr: String,
    pub description: String,
    pub stdout_logfile: String,
    pub stderr_logfile: String,
    #[serde(default)]
    pub memory_bytes: Option<u64>,
    #[serde(default)]
    pub threads: Option<u32>,
}

impl SupervisorProcessInfo {
    pub fn to_service_status(&self) -> ServiceStatus {
        match self.statename.to_ascii_uppercase().as_str() {
            "RUNNING" => ServiceStatus::Running,
            "STOPPED" | "EXITED" => ServiceStatus::Stopped,
            "FATAL" | "BACKOFF" => ServiceStatus::Failed,
            "STARTING" | "STOPPING" => ServiceStatus::Degraded,
            _ => ServiceStatus::Unknown,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorDaemonInfo {
    pub available: bool,
    pub endpoint: String,
    #[serde(default)]
    pub supervisor_version: Option<String>,
    #[serde(default)]
    pub api_version: Option<String>,
    #[serde(default)]
    pub identification: Option<String>,
    #[serde(default)]
    pub state_code: Option<i32>,
    #[serde(default)]
    pub state_name: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorSnapshot {
    pub daemon: SupervisorDaemonInfo,
    pub processes: Vec<SupervisorProcessInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorActionKind {
    Start,
    Stop,
    Restart,
    StartGroup,
    StopGroup,
    RestartGroup,
    StartAll,
    StopAll,
    RestartAll,
    ClearLog,
    ClearAllLogs,
    Signal,
    Reread,
    Update,
    RestartDaemon,
}

impl SupervisorActionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::StartGroup => "start_group",
            Self::StopGroup => "stop_group",
            Self::RestartGroup => "restart_group",
            Self::StartAll => "start_all",
            Self::StopAll => "stop_all",
            Self::RestartAll => "restart_all",
            Self::ClearLog => "clear_log",
            Self::ClearAllLogs => "clear_all_logs",
            Self::Signal => "signal",
            Self::Reread => "reread",
            Self::Update => "update",
            Self::RestartDaemon => "restart_daemon",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "start" => Some(Self::Start),
            "stop" => Some(Self::Stop),
            "restart" => Some(Self::Restart),
            "start_group" => Some(Self::StartGroup),
            "stop_group" => Some(Self::StopGroup),
            "restart_group" => Some(Self::RestartGroup),
            "start_all" => Some(Self::StartAll),
            "stop_all" => Some(Self::StopAll),
            "restart_all" => Some(Self::RestartAll),
            "clear_log" => Some(Self::ClearLog),
            "clear_all_logs" => Some(Self::ClearAllLogs),
            "signal" => Some(Self::Signal),
            "reread" => Some(Self::Reread),
            "update" => Some(Self::Update),
            "restart_daemon" => Some(Self::RestartDaemon),
            _ => None,
        }
    }

    pub const fn requires_target(self) -> bool {
        matches!(
            self,
            Self::Start
                | Self::Stop
                | Self::Restart
                | Self::StartGroup
                | Self::StopGroup
                | Self::RestartGroup
                | Self::ClearLog
                | Self::Signal
        )
    }
}

impl fmt::Display for SupervisorActionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorActionResult {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub added: Vec<String>,
    #[serde(default)]
    pub changed: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorLogStream {
    #[default]
    Stdout,
    Stderr,
}

impl SupervisorLogStream {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stdout" | "out" | "" => Some(Self::Stdout),
            "stderr" | "err" => Some(Self::Stderr),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorLogChunk {
    pub stream: SupervisorLogStream,
    pub data: String,
    pub offset: i64,
    pub overflow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorConfigFileSummary {
    pub filename: String,
    pub path: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub modified_at: Option<String>,
    #[serde(default)]
    pub programs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorConfigFile {
    pub filename: String,
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub programs: Vec<String>,
}

// ============================================================================
// Validation helpers
// ============================================================================

/// Normalizes and validates a POSIX signal name for `supervisor.signalProcess`.
pub fn validate_supervisor_signal(raw: &str) -> Result<&'static str, String> {
    let cleaned = raw.trim().to_ascii_uppercase();
    let stripped = cleaned.strip_prefix("SIG").unwrap_or(&cleaned);
    match stripped {
        "HUP" => Ok("HUP"),
        "INT" => Ok("INT"),
        "QUIT" => Ok("QUIT"),
        "KILL" => Ok("KILL"),
        "USR1" => Ok("USR1"),
        "USR2" => Ok("USR2"),
        "TERM" => Ok("TERM"),
        _ => Err(format!(
            "unsupported signal '{raw}'; allowed: HUP, INT, QUIT, TERM, USR1, USR2, KILL"
        )),
    }
}

/// Validates a Supervisor process (`group:name`) or group target name.
pub fn validate_supervisor_target_name(raw: &str) -> Result<&str, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 {
        return Err("supervisor target name must be 1..128 characters".to_owned());
    }
    if s.contains("..") {
        return Err("supervisor target name must not contain '..'".to_owned());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '@' | '-'))
    {
        return Err(format!(
            "supervisor target name '{s}' contains invalid characters"
        ));
    }
    Ok(s)
}

/// Strictly validates a local `conf.d` filename (`^[a-zA-Z0-9._-]+\.conf$`).
pub fn validate_supervisor_config_filename(raw: &str) -> Result<&str, String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 {
        return Err("config filename must be 1..128 characters".to_owned());
    }
    if s.starts_with('.') || s.contains("..") || s.contains(['/', '\\']) {
        return Err("config filename must not contain path traversal or leading dot".to_owned());
    }
    if !s.ends_with(".conf") || s == ".conf" {
        return Err("config filename must end with '.conf'".to_owned());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!("config filename '{s}' contains invalid characters"));
    }
    Ok(s)
}

/// Extracts `[program:foo]`, `[fcgi-program:bar]`, and `[group:baz]` names from an INI config.
pub fn extract_conf_programs(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(section) = trimmed
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .map(str::trim)
        {
            for prefix in ["program:", "fcgi-program:", "group:"] {
                if let Some(name) = section.strip_prefix(prefix).map(str::trim)
                    && !name.is_empty()
                    && !out.iter().any(|existing| existing == name)
                {
                    out.push(name.to_owned());
                }
            }
        }
    }
    out
}

// ============================================================================
// Minimal zero-dependency XML-RPC codec + HTTP response decoder
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlRpcValue {
    String(String),
    Int(i64),
    Bool(bool),
    Array(Vec<XmlRpcValue>),
    Struct(BTreeMap<String, XmlRpcValue>),
    Nil,
}

impl XmlRpcValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Int(n) => Some(*n != 0),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[XmlRpcValue]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&BTreeMap<String, XmlRpcValue>> {
        match self {
            Self::Struct(map) => Some(map),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlRpcFault {
    pub code: i32,
    pub message: String,
}

impl fmt::Display for XmlRpcFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.code != 0 {
            write!(f, "XML-RPC fault {}: {}", self.code, self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for XmlRpcFault {}

pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

pub fn unescape_xml(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        let Some(semi) = after_amp.find(';') else {
            out.push('&');
            rest = after_amp;
            continue;
        };
        let entity = &after_amp[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            s if s.starts_with("#x") || s.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&s[2..], 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            s if s.starts_with('#') => {
                if let Ok(code) = s[1..].parse::<u32>()
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after_amp[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn serialize_xmlrpc_value(val: &XmlRpcValue, out: &mut String) {
    out.push_str("<value>");
    match val {
        XmlRpcValue::String(s) => {
            out.push_str("<string>");
            out.push_str(&escape_xml(s));
            out.push_str("</string>");
        }
        XmlRpcValue::Int(n) => {
            out.push_str("<int>");
            out.push_str(&n.to_string());
            out.push_str("</int>");
        }
        XmlRpcValue::Bool(b) => {
            out.push_str("<boolean>");
            out.push(if *b { '1' } else { '0' });
            out.push_str("</boolean>");
        }
        XmlRpcValue::Array(items) => {
            out.push_str("<array><data>");
            for item in items {
                serialize_xmlrpc_value(item, out);
            }
            out.push_str("</data></array>");
        }
        XmlRpcValue::Struct(map) => {
            out.push_str("<struct>");
            for (k, v) in map {
                out.push_str("<member><name>");
                out.push_str(&escape_xml(k));
                out.push_str("</name>");
                serialize_xmlrpc_value(v, out);
                out.push_str("</member>");
            }
            out.push_str("</struct>");
        }
        XmlRpcValue::Nil => {
            out.push_str("<nil/>");
        }
    }
    out.push_str("</value>");
}

/// Serializes an XML-RPC `<methodCall>` body.
pub fn build_xmlrpc_call(method: &str, params: &[XmlRpcValue]) -> String {
    let mut out = String::with_capacity(128 + params.len() * 48);
    out.push_str(r#"<?xml version="1.0"?><methodCall><methodName>"#);
    out.push_str(&escape_xml(method));
    out.push_str("</methodName><params>");
    for p in params {
        out.push_str("<param>");
        serialize_xmlrpc_value(p, &mut out);
        out.push_str("</param>");
    }
    out.push_str("</params></methodCall>");
    out
}

/// Parses an XML-RPC `<methodResponse>` into either its return `XmlRpcValue` or `XmlRpcFault`.
pub fn parse_xmlrpc_response(xml: &str) -> Result<XmlRpcValue, XmlRpcFault> {
    let mut parser = XmlParser::new(xml);
    parser.skip_ws_and_meta();
    parser.expect_open_tag("methodResponse")?;
    parser.skip_ws_and_meta();

    let Some(next_tag) = parser.peek_tag_name() else {
        return Err(XmlRpcFault {
            code: 0,
            message: "empty XML-RPC methodResponse".to_owned(),
        });
    };

    if next_tag == "fault" {
        parser.expect_open_tag("fault")?;
        parser.skip_ws_and_meta();
        let fault_val = parser.parse_value()?;
        let mut code = -1;
        let mut message = "unknown XML-RPC fault".to_owned();
        if let Some(map) = fault_val.as_struct() {
            if let Some(c) = map.get("faultCode").and_then(XmlRpcValue::as_i64) {
                code = c as i32;
            }
            if let Some(m) = map.get("faultString").and_then(XmlRpcValue::as_str) {
                message = m.to_owned();
            }
        }
        return Err(XmlRpcFault { code, message });
    }

    if next_tag == "params" {
        let self_closed = parser.consume_open_or_self_closing("params")?;
        if self_closed {
            return Ok(XmlRpcValue::Nil);
        }
        parser.skip_ws_and_meta();
        if parser.peek_is_close_tag("params") {
            return Ok(XmlRpcValue::Nil);
        }
        parser.expect_open_tag("param")?;
        parser.skip_ws_and_meta();
        let val = parser.parse_value()?;
        return Ok(val);
    }

    Err(XmlRpcFault {
        code: 0,
        message: format!("unexpected XML-RPC response tag <{next_tag}>"),
    })
}

struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.rest().as_bytes().first() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_ws_and_meta(&mut self) {
        loop {
            self.skip_ws();
            let r = self.rest();
            if r.starts_with("<?") {
                if let Some(end) = r.find("?>") {
                    self.pos += end + 2;
                    continue;
                }
            } else if r.starts_with("<!--") {
                if let Some(end) = r.find("-->") {
                    self.pos += end + 3;
                    continue;
                }
            } else if r.starts_with("<!DOCTYPE")
                && let Some(end) = r.find('>')
            {
                self.pos += end + 1;
                continue;
            }
            break;
        }
    }

    fn peek_tag_name(&self) -> Option<&'a str> {
        let r = self.rest();
        if !r.starts_with('<') || r.starts_with("</") || r.starts_with("<!") || r.starts_with("<?")
        {
            return None;
        }
        let inner = &r[1..];
        let end = inner.find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')?;
        Some(&inner[..end])
    }

    fn peek_is_close_tag(&self, name: &str) -> bool {
        let r = self.rest();
        let Some(after) = r.strip_prefix("</") else {
            return false;
        };
        let Some(rest_name) = after.strip_prefix(name) else {
            return false;
        };
        rest_name.trim_start().starts_with('>')
    }

    fn expect_open_tag(&mut self, expected: &str) -> Result<(), XmlRpcFault> {
        let self_closed = self.consume_open_or_self_closing(expected)?;
        if self_closed {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("unexpected self-closing tag <{expected}/>"),
            });
        }
        Ok(())
    }

    /// Consumes `<expected ...>` or `<expected .../>`. Returns `true` if self-closing.
    fn consume_open_or_self_closing(&mut self, expected: &str) -> Result<bool, XmlRpcFault> {
        self.skip_ws_and_meta();
        let r = self.rest();
        if !r.starts_with('<') {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("expected <{expected}> in XML-RPC payload"),
            });
        }
        let Some(gt) = r.find('>') else {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("unterminated tag <{expected}>"),
            });
        };
        let tag_body = r[1..gt].trim();
        let self_closing = tag_body.ends_with('/');
        let clean = tag_body.trim_end_matches('/').trim();
        let name = clean
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        if name != expected {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("expected <{expected}>, got <{name}>"),
            });
        }
        self.pos += gt + 1;
        Ok(self_closing)
    }

    fn consume_close_tag(&mut self, expected: &str) -> Result<(), XmlRpcFault> {
        self.skip_ws_and_meta();
        let r = self.rest();
        if !r.starts_with("</") {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("expected </{expected}> in XML-RPC payload"),
            });
        }
        let Some(gt) = r.find('>') else {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("unterminated closing tag </{expected}>"),
            });
        };
        let name = r[2..gt].trim();
        if name != expected {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("expected </{expected}>, got </{name}>"),
            });
        }
        self.pos += gt + 1;
        Ok(())
    }

    fn read_text_until_close(&mut self, tag: &str) -> Result<String, XmlRpcFault> {
        let needle = format!("</{tag}");
        let r = self.rest();
        let Some(idx) = r.find(&needle) else {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("missing closing tag </{tag}>"),
            });
        };
        let text = unescape_xml(&r[..idx]);
        let after = &r[idx + needle.len()..];
        let Some(gt) = after.find('>') else {
            return Err(XmlRpcFault {
                code: 0,
                message: format!("unterminated closing tag </{tag}>"),
            });
        };
        self.pos += idx + needle.len() + gt + 1;
        Ok(text)
    }

    fn parse_value(&mut self) -> Result<XmlRpcValue, XmlRpcFault> {
        let self_closed = self.consume_open_or_self_closing("value")?;
        if self_closed {
            return Ok(XmlRpcValue::String(String::new()));
        }

        let start_pos = self.pos;
        self.skip_ws_and_meta();

        // Closing </value> immediately means empty string.
        if self.peek_is_close_tag("value") {
            self.consume_close_tag("value")?;
            return Ok(XmlRpcValue::String(String::new()));
        }

        // If no child tag starts here, the content of <value>...</value> is an untagged string.
        let Some(tag_name) = self.peek_tag_name() else {
            self.pos = start_pos;
            let raw = self.read_text_until_close("value")?;
            return Ok(XmlRpcValue::String(raw));
        };

        let val = match tag_name {
            "string" | "base64" | "dateTime.iso8601" | "double" => {
                let sc = self.consume_open_or_self_closing(tag_name)?;
                if sc {
                    XmlRpcValue::String(String::new())
                } else {
                    XmlRpcValue::String(self.read_text_until_close(tag_name)?)
                }
            }
            "int" | "i4" | "i8" => {
                let sc = self.consume_open_or_self_closing(tag_name)?;
                if sc {
                    XmlRpcValue::Int(0)
                } else {
                    let text = self.read_text_until_close(tag_name)?;
                    let n = text.trim().parse::<i64>().map_err(|_| XmlRpcFault {
                        code: 0,
                        message: format!("invalid XML-RPC integer '{text}'"),
                    })?;
                    XmlRpcValue::Int(n)
                }
            }
            "boolean" => {
                let sc = self.consume_open_or_self_closing("boolean")?;
                if sc {
                    XmlRpcValue::Bool(false)
                } else {
                    let text = self.read_text_until_close("boolean")?;
                    let b = match text.trim().to_ascii_lowercase().as_str() {
                        "1" | "true" => true,
                        "0" | "false" => false,
                        other => {
                            return Err(XmlRpcFault {
                                code: 0,
                                message: format!("invalid XML-RPC boolean '{other}'"),
                            });
                        }
                    };
                    XmlRpcValue::Bool(b)
                }
            }
            "nil" => {
                let sc = self.consume_open_or_self_closing("nil")?;
                if !sc {
                    self.consume_close_tag("nil")?;
                }
                XmlRpcValue::Nil
            }
            "array" => self.parse_array()?,
            "struct" => self.parse_struct()?,
            other => {
                return Err(XmlRpcFault {
                    code: 0,
                    message: format!("unsupported XML-RPC value type <{other}>"),
                });
            }
        };

        self.consume_close_tag("value")?;
        Ok(val)
    }

    fn parse_array(&mut self) -> Result<XmlRpcValue, XmlRpcFault> {
        let sc = self.consume_open_or_self_closing("array")?;
        if sc {
            return Ok(XmlRpcValue::Array(Vec::new()));
        }
        self.skip_ws_and_meta();
        let data_sc = self.consume_open_or_self_closing("data")?;
        let mut items = Vec::new();
        if !data_sc {
            loop {
                self.skip_ws_and_meta();
                if self.peek_is_close_tag("data") {
                    self.consume_close_tag("data")?;
                    break;
                }
                items.push(self.parse_value()?);
            }
        }
        self.consume_close_tag("array")?;
        Ok(XmlRpcValue::Array(items))
    }

    fn parse_struct(&mut self) -> Result<XmlRpcValue, XmlRpcFault> {
        let sc = self.consume_open_or_self_closing("struct")?;
        if sc {
            return Ok(XmlRpcValue::Struct(BTreeMap::new()));
        }
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws_and_meta();
            if self.peek_is_close_tag("struct") {
                self.consume_close_tag("struct")?;
                break;
            }
            self.expect_open_tag("member")?;
            self.skip_ws_and_meta();
            let name_sc = self.consume_open_or_self_closing("name")?;
            let key = if name_sc {
                String::new()
            } else {
                self.read_text_until_close("name")?
            };
            self.skip_ws_and_meta();
            let val = self.parse_value()?;
            self.consume_close_tag("member")?;
            map.insert(key, val);
        }
        Ok(XmlRpcValue::Struct(map))
    }
}

/// Decodes a raw HTTP/1.x response into `(status_code, decoded_body)`, supporting
/// both `Content-Length` and `Transfer-Encoding: chunked` responses.
pub fn decode_http_response(raw: &[u8]) -> Result<(u16, String), String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, 4usize))
        .or_else(|| {
            raw.windows(2)
                .position(|w| w == b"\n\n")
                .map(|i| (i, 2usize))
        });

    let Some((header_end, sep_len)) = split else {
        let text = String::from_utf8_lossy(raw).into_owned();
        if text.trim_start().starts_with("<?xml")
            || text.trim_start().starts_with("<methodResponse")
        {
            return Ok((200, text));
        }
        return Err("malformed HTTP response from supervisord".to_owned());
    };

    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("invalid HTTP status line: '{status_line}'"))?;

    let is_chunked = lines.any(|line| {
        if let Some((k, v)) = line.split_once(':') {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        } else {
            false
        }
    });

    let body_bytes = &raw[header_end + sep_len..];
    let decoded = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    Ok((status_code, String::from_utf8_lossy(&decoded).into_owned()))
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") {
        let size_line = String::from_utf8_lossy(&input[..crlf]);
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid HTTP chunk size '{hex_part}'"))?;
        input = &input[crlf + 2..];
        if chunk_len == 0 {
            break;
        }
        if input.len() < chunk_len {
            out.extend_from_slice(input);
            break;
        }
        out.extend_from_slice(&input[..chunk_len]);
        input = &input[chunk_len..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

// ============================================================================
// Typed Supervisor XML-RPC response decoders
// ============================================================================

pub fn parse_process_info(val: &XmlRpcValue) -> Option<SupervisorProcessInfo> {
    let map = val.as_struct()?;
    let name = map
        .get("name")
        .and_then(XmlRpcValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let group = map
        .get("group")
        .and_then(XmlRpcValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| name.clone());
    let full_name = format!("{group}:{name}");
    let state = map
        .get("state")
        .and_then(XmlRpcValue::as_i64)
        .unwrap_or(1000) as i32;
    let statename = map
        .get("statename")
        .and_then(XmlRpcValue::as_str)
        .unwrap_or("UNKNOWN")
        .trim()
        .to_owned();
    let pid = map
        .get("pid")
        .and_then(XmlRpcValue::as_i64)
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(0);
    let start = map.get("start").and_then(XmlRpcValue::as_i64).unwrap_or(0);
    let stop = map.get("stop").and_then(XmlRpcValue::as_i64).unwrap_or(0);
    let now = map.get("now").and_then(XmlRpcValue::as_i64).unwrap_or(0);
    let uptime_secs = if statename.eq_ignore_ascii_case("RUNNING") && start > 0 && now >= start {
        Some((now - start) as u64)
    } else {
        None
    };
    let exitstatus = map
        .get("exitstatus")
        .and_then(XmlRpcValue::as_i64)
        .unwrap_or(0) as i32;
    let spawnerr = map
        .get("spawnerr")
        .and_then(XmlRpcValue::as_str)
        .unwrap_or("")
        .to_owned();
    let description = map
        .get("description")
        .and_then(XmlRpcValue::as_str)
        .unwrap_or("")
        .to_owned();
    let stdout_logfile = map
        .get("stdout_logfile")
        .and_then(XmlRpcValue::as_str)
        .unwrap_or("")
        .to_owned();
    let stderr_logfile = map
        .get("stderr_logfile")
        .and_then(XmlRpcValue::as_str)
        .unwrap_or("")
        .to_owned();

    Some(SupervisorProcessInfo {
        name,
        group,
        full_name,
        state,
        statename,
        pid,
        start,
        stop,
        now,
        uptime_secs,
        exitstatus,
        spawnerr,
        description,
        stdout_logfile,
        stderr_logfile,
        memory_bytes: None,
        threads: None,
    })
}

pub fn parse_all_process_info(val: &XmlRpcValue) -> Vec<SupervisorProcessInfo> {
    let Some(items) = val.as_array() else {
        return Vec::new();
    };
    let mut processes: Vec<SupervisorProcessInfo> =
        items.iter().filter_map(parse_process_info).collect();
    processes.sort_by(|a, b| a.group.cmp(&b.group).then_with(|| a.name.cmp(&b.name)));
    processes
}

pub fn parse_daemon_state(val: &XmlRpcValue) -> Option<(i32, String)> {
    let map = val.as_struct()?;
    let code = map.get("statecode").and_then(XmlRpcValue::as_i64)? as i32;
    let name = map
        .get("statename")
        .and_then(XmlRpcValue::as_str)
        .unwrap_or("UNKNOWN")
        .to_owned();
    Some((code, name))
}

pub fn parse_tail_log_result(
    stream: SupervisorLogStream,
    val: &XmlRpcValue,
) -> Result<SupervisorLogChunk, String> {
    let items = val
        .as_array()
        .ok_or_else(|| "expected array from tailProcessLog".to_owned())?;
    if items.len() < 3 {
        return Err(format!(
            "expected 3-element array from tailProcessLog, got {}",
            items.len()
        ));
    }
    let data = items[0].as_str().unwrap_or("").to_owned();
    let offset = items[1].as_i64().unwrap_or(0);
    let overflow = items[2].as_bool().unwrap_or(false);
    Ok(SupervisorLogChunk {
        stream,
        data,
        offset,
        overflow,
    })
}

pub type ReloadConfigDiff = (Vec<String>, Vec<String>, Vec<String>);

/// Parses `supervisor.reloadConfig()` return value: `[[[added], [changed], [removed]]]`.
pub fn parse_reload_config_result(val: &XmlRpcValue) -> Result<ReloadConfigDiff, String> {
    let outer = val
        .as_array()
        .ok_or_else(|| "expected array from supervisor.reloadConfig".to_owned())?;
    let tuple = if outer.len() == 1 && outer[0].as_array().is_some() {
        outer[0].as_array().unwrap()
    } else {
        outer
    };
    if tuple.len() < 3 {
        return Err(format!(
            "expected [added, changed, removed] from supervisor.reloadConfig, got {} items",
            tuple.len()
        ));
    }
    let extract_list = |v: &XmlRpcValue| -> Vec<String> {
        v.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok((
        extract_list(&tuple[0]),
        extract_list(&tuple[1]),
        extract_list(&tuple[2]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_escapes_xmlrpc_call() {
        let xml = build_xmlrpc_call(
            "supervisor.startProcess",
            &[
                XmlRpcValue::String("grp:bot<1>&test".into()),
                XmlRpcValue::Bool(true),
            ],
        );
        assert!(xml.contains("<methodName>supervisor.startProcess</methodName>"));
        assert!(xml.contains("<string>grp:bot&lt;1&gt;&amp;test</string>"));
        assert!(xml.contains("<boolean>1</boolean>"));
    }

    #[test]
    fn parses_full_process_info_with_self_closing_and_entities() {
        let xml = r#"<?xml version='1.0'?>
<methodResponse>
<params>
<param>
<value><array><data>
  <value><struct>
    <member><name>name</name><value><string>worker_00</string></value></member>
    <member><name>group</name><value><string>workers</string></value></member>
    <member><name>state</name><value><i4>20</i4></value></member>
    <member><name>statename</name><value><string>RUNNING</string></value></member>
    <member><name>pid</name><value><int>4321</int></value></member>
    <member><name>start</name><value><int>1700000000</int></value></member>
    <member><name>stop</name><value><int>0</int></value></member>
    <member><name>now</name><value><int>1700003665</int></value></member>
    <member><name>exitstatus</name><value><int>0</int></value></member>
    <member><name>spawnerr</name><value><string/></value></member>
    <member><name>description</name><value><string>pid 4321, uptime 1:01:05 &amp; ok</string></value></member>
    <member><name>stdout_logfile</name><value><string>/var/log/supervisor/worker.log</string></value></member>
    <member><name>stderr_logfile</name><value><string>/var/log/supervisor/worker.err.log</string></value></member>
  </struct></value>
</data></array></value>
</param>
</params>
</methodResponse>"#;

        let parsed = parse_xmlrpc_response(xml).expect("parse response");
        let procs = parse_all_process_info(&parsed);
        assert_eq!(procs.len(), 1);
        let p = &procs[0];
        assert_eq!(p.full_name, "workers:worker_00");
        assert_eq!(p.state, 20);
        assert_eq!(p.pid, 4321);
        assert_eq!(p.uptime_secs, Some(3665));
        assert_eq!(p.spawnerr, "");
        assert_eq!(p.description, "pid 4321, uptime 1:01:05 & ok");
        assert_eq!(p.stdout_logfile, "/var/log/supervisor/worker.log");
    }

    #[test]
    fn parses_xmlrpc_fault_code_and_string() {
        let xml = r#"<?xml version='1.0'?>
<methodResponse>
<fault>
  <value><struct>
    <member><name>faultCode</name><value><int>70</int></value></member>
    <member><name>faultString</name><value><string>NOT_RUNNING: workers:worker_00</string></value></member>
  </struct></value>
</fault>
</methodResponse>"#;
        let err = parse_xmlrpc_response(xml).unwrap_err();
        assert_eq!(err.code, FAULT_NOT_RUNNING);
        assert_eq!(err.message, "NOT_RUNNING: workers:worker_00");
    }

    #[test]
    fn parses_tail_log_and_reload_config_arrays() {
        let tail_xml = r#"<methodResponse><params><param><value><array><data>
          <value><string>line 1 &lt;ok&gt;&#10;line 2</string></value>
          <value><int>4096</int></value>
          <value><boolean>0</boolean></value>
        </data></array></value></param></params></methodResponse>"#;
        let tail_val = parse_xmlrpc_response(tail_xml).expect("tail parse");
        let chunk = parse_tail_log_result(SupervisorLogStream::Stdout, &tail_val).expect("chunk");
        assert_eq!(chunk.data, "line 1 <ok>\nline 2");
        assert_eq!(chunk.offset, 4096);
        assert!(!chunk.overflow);

        let reload_xml = r#"<methodResponse><params><param><value><array><data>
          <value><array><data>
            <value><array><data><value><string>new-bot</string></value></data></array></value>
            <value><array><data><value><string>api</string></value></data></array></value>
            <value><array><data/></array></value>
          </data></array></value>
        </data></array></value></param></params></methodResponse>"#;
        let reload_val = parse_xmlrpc_response(reload_xml).expect("reload parse");
        let (added, changed, removed) = parse_reload_config_result(&reload_val).expect("diff");
        assert_eq!(added, vec!["new-bot"]);
        assert_eq!(changed, vec!["api"]);
        assert!(removed.is_empty());
    }

    #[test]
    fn decodes_chunked_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/xml\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (status, body) = decode_http_response(raw).expect("chunked");
        assert_eq!(status, 200);
        assert_eq!(body, "hello world");
    }

    #[test]
    fn validates_signals_targets_filenames_and_extracts_programs() {
        assert_eq!(validate_supervisor_signal("sighup").unwrap(), "HUP");
        assert_eq!(validate_supervisor_signal("TERM").unwrap(), "TERM");
        assert!(validate_supervisor_signal("SEGV").is_err());

        assert!(validate_supervisor_target_name("workers:bot_01").is_ok());
        assert!(validate_supervisor_target_name("../evil").is_err());
        assert!(validate_supervisor_target_name("foo/bar").is_err());

        assert!(validate_supervisor_config_filename("my-bot.conf").is_ok());
        assert!(validate_supervisor_config_filename("../evil.conf").is_err());
        assert!(validate_supervisor_config_filename(".hidden.conf").is_err());
        assert!(validate_supervisor_config_filename("bad.ini").is_err());

        let conf = "[program:bot-a]\ncommand=python3 a.py\n[group:bots]\nprograms=bot-a\n";
        assert_eq!(extract_conf_programs(conf), vec!["bot-a", "bots"]);
    }
}
