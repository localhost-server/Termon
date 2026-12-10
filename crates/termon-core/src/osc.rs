const MAX_OSC_BYTES: usize = 4096;
const MAX_CSI_BYTES: usize = 256;

/// Semantic shell-integration and terminal-mode events parsed passively from a PTY output stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OscEvent {
    /// Working directory reported via `OSC 7`.
    CwdChanged(String),
    /// Prompt rendering started (`OSC 133;A`).
    PromptStart,
    /// Prompt finished / user input began (`OSC 133;B`).
    CommandStart,
    /// Exact command line reported by shell preexec hook (`OSC 633;E;<percent-encoded-cmd>`).
    CommandLine(String),
    /// User pressed Enter / command execution started (`OSC 133;C`).
    CommandExecuted,
    /// Command finished with an optional exit status (`OSC 133;D[;exit_code]`).
    CommandFinished(Option<i32>),
    /// Alternate screen buffer toggled via `CSI ?1049h` (`true`) or `CSI ?1049l` (`false`).
    AltScreenChanged(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Normal,
    Esc,
    Osc,
    OscEsc,
    Csi,
}

/// Finite-state streaming parser for `OSC 7`, `OSC 133`, and `CSI ?1049h`/`l` sequences.
///
/// Handles arbitrary chunk boundaries, both `BEL` (`\x07`) and `ST` (`\x1b\\`) terminators,
/// and caps internal escape buffers so malformed sequences cannot grow unboundedly.
#[derive(Debug, Clone)]
pub struct OscParser {
    state: ParserState,
    osc_buf: Vec<u8>,
    osc_overflow: bool,
    csi_buf: Vec<u8>,
    csi_overflow: bool,
    expected_nonce: Option<String>,
    expected_host: Option<String>,
}

impl Default for OscParser {
    fn default() -> Self {
        Self::new()
    }
}

impl OscParser {
    /// Create a new streaming parser in its initial state with no nonce/hostname restrictions.
    pub fn new() -> Self {
        Self::with_security(None, None)
    }

    /// Create a streaming parser that validates `OSC 633;E` against `expected_nonce` (when `Some`)
    /// and validates `OSC 7` hostnames against `expected_host` (when `Some`, also permitting empty
    /// host, `localhost`, `127.0.0.1`, `::1`, and local Windows drive URIs).
    pub fn with_security(expected_nonce: Option<String>, expected_host: Option<String>) -> Self {
        Self {
            state: ParserState::Normal,
            osc_buf: Vec::new(),
            osc_overflow: false,
            csi_buf: Vec::new(),
            csi_overflow: false,
            expected_nonce: expected_nonce.filter(|s| !s.is_empty()),
            expected_host: expected_host.filter(|s| !s.trim().is_empty()),
        }
    }

    /// Feed a chunk of PTY output bytes and return any completed events in stream order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<OscEvent> {
        let mut events = Vec::new();
        for &byte in bytes {
            match self.state {
                ParserState::Normal => {
                    if byte == 0x1b {
                        self.state = ParserState::Esc;
                    }
                }
                ParserState::Esc => match byte {
                    b']' => {
                        self.reset_osc();
                        self.state = ParserState::Osc;
                    }
                    b'[' => {
                        self.reset_csi();
                        self.state = ParserState::Csi;
                    }
                    0x1b => {
                        self.state = ParserState::Esc;
                    }
                    _ => {
                        self.state = ParserState::Normal;
                    }
                },
                ParserState::Osc => match byte {
                    0x07 => {
                        if !self.osc_overflow {
                            if let Some(event) = parse_osc(
                                &self.osc_buf,
                                self.expected_nonce.as_deref(),
                                self.expected_host.as_deref(),
                            ) {
                                events.push(event);
                            }
                        }
                        self.reset_osc();
                        self.state = ParserState::Normal;
                    }
                    0x1b => {
                        self.state = ParserState::OscEsc;
                    }
                    _ => {
                        if !self.osc_overflow {
                            if self.osc_buf.len() < MAX_OSC_BYTES {
                                self.osc_buf.push(byte);
                            } else {
                                self.osc_overflow = true;
                            }
                        }
                    }
                },
                ParserState::OscEsc => match byte {
                    b'\\' => {
                        if !self.osc_overflow {
                            if let Some(event) = parse_osc(
                                &self.osc_buf,
                                self.expected_nonce.as_deref(),
                                self.expected_host.as_deref(),
                            ) {
                                events.push(event);
                            }
                        }
                        self.reset_osc();
                        self.state = ParserState::Normal;
                    }
                    b']' => {
                        // Previous OSC was unterminated; start the new OSC cleanly.
                        self.reset_osc();
                        self.state = ParserState::Osc;
                    }
                    b'[' => {
                        self.reset_osc();
                        self.reset_csi();
                        self.state = ParserState::Csi;
                    }
                    0x1b => {
                        self.reset_osc();
                        self.state = ParserState::Esc;
                    }
                    _ => {
                        self.reset_osc();
                        self.state = ParserState::Normal;
                    }
                },
                ParserState::Csi => match byte {
                    0x1b => {
                        self.reset_csi();
                        self.state = ParserState::Esc;
                    }
                    0x18 | 0x1a => {
                        self.reset_csi();
                        self.state = ParserState::Normal;
                    }
                    0x40..=0x7e => {
                        if !self.csi_overflow {
                            if let Some(event) = parse_csi(&self.csi_buf, byte) {
                                events.push(event);
                            }
                        }
                        self.reset_csi();
                        self.state = ParserState::Normal;
                    }
                    0x20..=0x3f => {
                        if !self.csi_overflow {
                            if self.csi_buf.len() < MAX_CSI_BYTES {
                                self.csi_buf.push(byte);
                            } else {
                                self.csi_overflow = true;
                            }
                        }
                    }
                    _ => {
                        // Ignore C0 controls interleaved inside CSI sequences.
                    }
                },
            }
        }
        events
    }

    fn reset_osc(&mut self) {
        self.osc_buf.clear();
        self.osc_overflow = false;
    }

    fn reset_csi(&mut self) {
        self.csi_buf.clear();
        self.csi_overflow = false;
    }
}

fn parse_csi(params: &[u8], final_byte: u8) -> Option<OscEvent> {
    if params == b"?1049" {
        match final_byte {
            b'h' => Some(OscEvent::AltScreenChanged(true)),
            b'l' => Some(OscEvent::AltScreenChanged(false)),
            _ => None,
        }
    } else {
        None
    }
}

fn parse_osc(
    payload: &[u8],
    expected_nonce: Option<&str>,
    expected_host: Option<&str>,
) -> Option<OscEvent> {
    let text = String::from_utf8_lossy(payload);
    let (code, body) = text.split_once(';')?;
    match code {
        "7" => parse_osc7_cwd(body, expected_host).map(OscEvent::CwdChanged),
        "133" => parse_osc133(body),
        "633" => parse_osc633(body, expected_nonce),
        _ => None,
    }
}

fn parse_osc633(body: &str, expected_nonce: Option<&str>) -> Option<OscEvent> {
    let (kind, rest) = body.split_once(';')?;
    if kind != "E" {
        return None;
    }
    // VS Code OSC 633;E may carry `;nonce` — Termon percent-encodes `;` inside commands as `%3B`.
    let (encoded_cmd, nonce_opt) = match rest.split_once(';') {
        Some((cmd, nonce)) => (cmd, Some(nonce)),
        None => (rest, None),
    };
    if let Some(expected) = expected_nonce {
        if nonce_opt != Some(expected) {
            return None;
        }
    }
    let decoded = percent_decode(encoded_cmd);
    if decoded.is_empty() {
        None
    } else {
        Some(OscEvent::CommandLine(decoded))
    }
}

fn parse_osc133(body: &str) -> Option<OscEvent> {
    let (kind, rest) = match body.split_once(';') {
        Some((k, r)) => (k, Some(r)),
        None => (body, None),
    };
    match kind {
        "A" => Some(OscEvent::PromptStart),
        "B" => Some(OscEvent::CommandStart),
        "C" => Some(OscEvent::CommandExecuted),
        "D" => {
            let code = rest
                .and_then(|r| r.split(';').next())
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<i32>().ok());
            Some(OscEvent::CommandFinished(code))
        }
        _ => None,
    }
}

fn is_local_osc7_host(host: &str, expected_host: &str) -> bool {
    let h = host.trim();
    if h.is_empty()
        || h.eq_ignore_ascii_case("localhost")
        || h == "127.0.0.1"
        || h == "::1"
        || h == "[::1]"
    {
        return true;
    }
    let local = expected_host.trim();
    if local.is_empty() {
        return true;
    }
    if h.eq_ignore_ascii_case(local) {
        return true;
    }
    // Accept short hostname when machine hostname is an FQDN (e.g. `kali.local` -> `kali`),
    // or `<local>.local` mDNS form when machine hostname is short.
    if let Some((short, _)) = local.split_once('.') {
        if !short.is_empty() && h.eq_ignore_ascii_case(short) {
            return true;
        }
    } else if h.eq_ignore_ascii_case(&format!("{local}.local")) {
        return true;
    }
    false
}

fn parse_osc7_cwd(body: &str, expected_host: Option<&str>) -> Option<String> {
    if !body
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"))
    {
        return None;
    }
    let after_scheme = &body[7..];
    let raw_path = if starts_with_windows_drive(after_scheme) {
        after_scheme
    } else {
        let slash_idx = after_scheme.find('/')?;
        let host = &after_scheme[..slash_idx];
        if let Some(local_host) = expected_host {
            if !is_local_osc7_host(host, local_host) {
                return None;
            }
        }
        &after_scheme[slash_idx..]
    };

    let decoded = percent_decode(raw_path);
    let normalized = strip_windows_leading_slash(&decoded);
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_string())
    }
}

fn starts_with_windows_drive(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

fn strip_windows_leading_slash(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
    {
        &path[1..]
    } else {
        path
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
