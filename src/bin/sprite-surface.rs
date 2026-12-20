//! sprite-surface — the estate's presentation layer for sprite animation.
//! Fold provenance (2026-12-19): this driver was folded into the periscope repo from qompassai/sprite-surface @ 2b184aa (MIT) under the sprite-surface to Periscope fold determination (hatch workspace/sprite-surface-mcp-home-20261219/DETERMINATION.md). It stays a standalone binary with its own CLI (convert/freeze/hash/play/probe/stop/reset); the broker sprite family drives the play path through the bridge + line-socket contract, unchanged. Periscope itself is Apache-2.0; this file keeps its original MIT terms (see the sprite-surface repo history).
//!
//! Design (D-1397 discipline): a frozen, hashed clip spec in; deterministic
//! playback decisions out. ONE filmstrip image carries every frame of
//! every clip; it is transmitted ONCE, requested from the terminal by
//! image NUMBER (`I=`, so the surface never squats on a hardcoded image
//! id and never deletes another program's images), and playback is
//! placement-only: each tick re-places a source rectangle of the strip
//! (a=p replace semantics on a fixed (image-number, placement) pair).
//! No `a=f` animation frames anywhere (they segfault nvim on this stack;
//! diagnosis of record). Travel and anchoring are the same re-place.
//!   float       — the editor bridge reports a floating window's screen
//!                 rectangle; placement is re-issued at that rectangle when
//!                 it changes. Position is a property of the layout.
//!   placeholder — NOT ADAPTED (see RECORD); the driver refuses the mode.
//! The cursor is never an input to placement (C=1 on every placement).
//!
//! Capability detection is by protocol QUERY, not terminal name: the
//! `probe` subcommand (and `play --exclusive` at startup) sends the
//! spec's support query + `e=` feature queries + a mode-2026 DECRQM and
//! reports the measured feature matrix. Inside tmux the driver requires
//! allow-passthrough and wraps output in the tmux DCS envelope, or
//! abstains by name. Eviction is audible: placements carry q=1 (errors
//! are NOT suppressed), and an ENOENT reply — forwarded by the bridge
//! (nvim mode) or read off the tty directly (exclusive mode) — triggers
//! exactly one re-transmit per notice, rate-limited.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- tmux + caps + raw tty (inserted by patch A)

/// tmux passthrough state, resolved once per process: None = not in tmux,
/// Some(true) = allow-passthrough on/all (wrap), Some(false) = off (abstain).
static TMUX_WRAP: OnceLock<Option<bool>> = OnceLock::new();

fn tmux_wrap() -> Option<bool> {
    *TMUX_WRAP.get_or_init(|| {
        env::var_os("TMUX")?;
        let out = std::process::Command::new("tmux")
            .args(["show-options", "-pqv", "allow-passthrough"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| {
                std::process::Command::new("tmux")
                    .args(["show-options", "-gqv", "allow-passthrough"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            });
        match out.as_deref() {
            Some("on") | Some("all") => Some(true),
            _ => Some(false),
        }
    })
}

/// Wrap one complete output burst in the tmux DCS passthrough envelope
/// (ESC P tmux; ... ESC \\), with every ESC inside doubled. Callers pass
/// whole bursts of complete sequences only.
fn tmux_wrap_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 16);
    out.extend_from_slice(b"\x1bPtmux;");
    for &b in bytes {
        if b == 0x1b {
            out.push(0x1b);
        }
        out.push(b);
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

// ---------------------------------------------------------------- caps
// Capability set, probed by query (kitty graphics-protocol feature queries,
// DECRQM for mode 2026) — never inferred from the terminal's name. The same
// struct is what the nvim bridge writes to the --caps file after collecting
// TermResponse replies, and what `probe` prints.

#[derive(Debug, Clone, Default)]
struct Caps {
    graphics: bool,
    placeholders: bool,
    cursor_policy: bool,
    anim_load: bool,
    anim_control: bool,
    anim_compose: bool,
    sync2026: bool,
}

impl Caps {
    fn line(&self) -> String {
        format!(
            "caps graphics={} placeholders={} cursor_policy={} anim_load={} anim_control={} anim_compose={} sync2026={}",
            self.graphics,
            self.placeholders,
            self.cursor_policy,
            self.anim_load,
            self.anim_control,
            self.anim_compose,
            self.sync2026
        )
    }
    fn from_file(path: &Path) -> Result<Caps, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("caps file: {e}"))?;
        let mut c = Caps::default();
        for tok in text.split_whitespace() {
            if let Some((k, v)) = tok.split_once('=') {
                let b = v == "true" || v == "1";
                match k {
                    "graphics" => c.graphics = b,
                    "placeholders" => c.placeholders = b,
                    "cursor_policy" => c.cursor_policy = b,
                    "anim_load" => c.anim_load = b,
                    "anim_control" => c.anim_control = b,
                    "anim_compose" => c.anim_compose = b,
                    "sync2026" => c.sync2026 = b,
                    _ => {}
                }
            }
        }
        Ok(c)
    }
    /// Fallback when no probe data exists (nvim mode without a caps file):
    /// the environment-variable guess the stack shipped with. Playback of
    /// the filmstrip needs only `graphics`; everything else stays off.
    fn from_env_guess() -> Caps {
        let term = env::var("TERM").unwrap_or_default();
        let prog = env::var("TERM_PROGRAM").unwrap_or_default();
        let graphics = term.contains("kitty")
            || term.contains("ghostty")
            || term.contains("wezterm")
            || prog == "WezTerm";
        Caps {
            graphics,
            ..Default::default()
        }
    }
}

/// Parse collected terminal replies into a Caps. `replies` is the raw byte
/// stream read from the tty after the probe burst: APC graphics replies
/// (ESC _ G <ctrl> ; <msg> ESC \\), the DA1 reply (ESC [ ? ... c) and the
/// DECRQM reply for mode 2026 (ESC [ ? 2026 ; <n> $ y).
fn caps_from_replies(replies: &[u8]) -> Caps {
    let mut c = Caps::default();
    // DA1 present at all -> we heard the terminal; graphics support is
    // proven by any graphics reply arriving before it.
    let text = String::from_utf8_lossy(replies);
    for part in text.split("\x1b_G").skip(1) {
        let ctrl = part.split([';', '\u{1b}']).next().unwrap_or("");
        c.graphics = true;
        // feature-query replies echo e=<action> plus supported keys
        let has = |k: &str| ctrl.split(',').any(|kv| kv == k);
        if has("e=T") && has("U=1") {
            c.placeholders = true;
        }
        if has("e=T") && has("C=1") {
            c.cursor_policy = true;
        }
        if has("e=f") {
            c.anim_load = true;
        }
        if has("e=a") {
            c.anim_control = true;
        }
        if has("e=c") {
            c.anim_compose = true;
        }
    }
    if text.contains("\x1b[?2026;1$y") || text.contains("\x1b[?2026;2$y") {
        c.sync2026 = true;
    }
    c
}

// ---------------------------------------------------------------- raw tty
// Minimal termios FFI (Linux): save/restore + raw mode for probe and for
// --exclusive play, where the driver itself must read protocol replies.

#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    c_iflag: u32,
    c_oflag: u32,
    c_cflag: u32,
    c_lflag: u32,
    c_line: u8,
    c_cc: [u8; 32],
    c_ispeed: u32,
    c_ospeed: u32,
}

unsafe extern "C" {
    fn tcgetattr(fd: i32, termios: *mut Termios) -> i32;
    fn tcsetattr(fd: i32, action: i32, termios: *const Termios) -> i32;
}

const TCSANOW: i32 = 0;
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;
const ISIG: u32 = 0x0001;
const IEXTEN: u32 = 0x8000;
const ICRNL: u32 = 0x0100;
const IXON: u32 = 0x0400;
const OPOST: u32 = 0x0001;

struct RawGuard {
    fd: i32,
    saved: Termios,
}

impl RawGuard {
    fn new(fd: i32) -> Option<RawGuard> {
        let mut t = Termios {
            c_iflag: 0,
            c_oflag: 0,
            c_cflag: 0,
            c_lflag: 0,
            c_line: 0,
            c_cc: [0; 32],
            c_ispeed: 0,
            c_ospeed: 0,
        };
        if unsafe { tcgetattr(fd, &mut t) } != 0 {
            return None;
        }
        let saved = t;
        t.c_iflag &= !(ICRNL | IXON);
        t.c_lflag &= !(ICANON | ECHO | ISIG | IEXTEN);
        t.c_oflag &= !OPOST;
        t.c_cc[6] = 0; // VMIN
        t.c_cc[5] = 0; // VTIME
        if unsafe { tcsetattr(fd, TCSANOW, &t) } != 0 {
            return None;
        }
        Some(RawGuard { fd, saved })
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        unsafe { tcsetattr(self.fd, TCSANOW, &self.saved) };
    }
}

/// One graphics reply extracted from the reply stream.
#[derive(Debug, Clone, PartialEq)]
enum GfxReply {
    Ok {
        id: Option<u32>,
        number: Option<u32>,
    },
    Enoent {
        id: Option<u32>,
    },
    Other(String),
}

fn parse_gfx_reply(ctrl: &str, msg: &str) -> GfxReply {
    let mut id = None;
    let mut number = None;
    for kv in ctrl.split(',') {
        if let Some((k, v)) = kv.split_once('=') {
            match k {
                "i" => id = v.parse().ok(),
                "I" => number = v.parse().ok(),
                _ => {}
            }
        }
    }
    if msg == "OK" {
        GfxReply::Ok { id, number }
    } else if msg.starts_with("ENOENT") {
        GfxReply::Enoent { id }
    } else {
        GfxReply::Other(format!("{ctrl};{msg}"))
    }
}

/// Extract every complete APC graphics reply from a byte buffer; returns
/// the replies and the unconsumed tail (a partial reply split across reads).
fn extract_gfx_replies(buf: &[u8]) -> (Vec<GfxReply>, Vec<u8>) {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < buf.len() {
        if buf[i] == 0x1b && buf[i + 1] == b'_' && buf[i + 2] == b'G' {
            // find the ST terminator ESC \
            let mut j = i + 3;
            let mut end = None;
            while j + 1 < buf.len() {
                if buf[j] == 0x1b && buf[j + 1] == b'\\' {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            let Some(e) = end else { break };
            let inner = String::from_utf8_lossy(&buf[i + 3..e]).to_string();
            let (ctrl, msg) = inner.split_once(';').unwrap_or((&inner, ""));
            out.push(parse_gfx_reply(ctrl, msg));
            i = e + 2;
        } else {
            i += 1;
        }
    }
    (out, buf[i.min(buf.len())..].to_vec())
}

// ---------------------------------------------------------------- SHA-256

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buflen: usize,
    total: u64,
}

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    fn new() -> Self {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buflen: 0,
            total: 0,
        }
    }
    fn block(&mut self, b: &[u8]) {
        debug_assert_eq!(b.len(), 64);
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) = (
            self.state[0],
            self.state[1],
            self.state[2],
            self.state[3],
            self.state[4],
            self.state[5],
            self.state[6],
            self.state[7],
        );
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buflen > 0 {
            let take = std::cmp::min(64 - self.buflen, data.len());
            self.buf[self.buflen..self.buflen + take].copy_from_slice(&data[..take]);
            self.buflen += take;
            data = &data[take..];
            if self.buflen == 64 {
                let b = self.buf;
                self.block(&b);
                self.buflen = 0;
            }
        }
        while data.len() >= 64 {
            self.block(&data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buflen = data.len();
        }
    }
    fn finish(mut self) -> [u8; 32] {
        let bits = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buflen != 56 {
            self.update(&[0]);
        }
        // buflen == 56: append length manually (update() would count it)
        self.buf[56..64].copy_from_slice(&bits.to_be_bytes());
        let b = self.buf;
        self.block(&b);
        let mut out = [0u8; 32];
        for i in 0..8 {
            out[4 * i..4 * i + 4].copy_from_slice(&self.state[i].to_be_bytes());
        }
        out
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    let digest = h.finish();
    let mut s = String::with_capacity(64);
    for byte in digest {
        s.push_str(&format!("{byte:02x}"));
    }
    s
}

// ---------------------------------------------------------------- base64

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------- JSON
// Minimal JSON for our own spec format: bounded parser + canonical writer.
// Canonical form: object keys sorted, no whitespace, numbers as integers.

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_int(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }
    fn canonical(&self) -> String {
        let mut s = String::new();
        self.write_canonical(&mut s);
        s
    }
    fn write_canonical(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Str(s) => write_json_string(out, s),
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_canonical(out);
                }
                out.push(']');
            }
            Json::Obj(pairs) => {
                let mut sorted: Vec<&(String, Json)> = pairs.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                out.push('{');
                for (i, (k, v)) in sorted.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(out, k);
                    out.push(':');
                    v.write_canonical(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(text: &'a str) -> Result<Json, String> {
        let mut p = JsonParser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(format!("trailing data at byte {}", p.pos));
        }
        Ok(v)
    }
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }
    fn peek(&self) -> Result<u8, String> {
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "unexpected end of input".to_string())
    }
    fn value(&mut self) -> Result<Json, String> {
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut pairs = Vec::new();
                self.skip_ws();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(Json::Obj(pairs));
                }
                loop {
                    self.skip_ws();
                    let key = match self.value()? {
                        Json::Str(s) => s,
                        _ => return Err("object key must be a string".into()),
                    };
                    self.skip_ws();
                    if self.peek()? != b':' {
                        return Err("expected ':' in object".into());
                    }
                    self.pos += 1;
                    self.skip_ws();
                    let val = self.value()?;
                    pairs.push((key, val));
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(Json::Obj(pairs));
                        }
                        c => return Err(format!("expected ',' or '}}', got '{}'", c as char)),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek()? == b']' {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    self.skip_ws();
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Ok(Json::Arr(items));
                        }
                        c => return Err(format!("expected ',' or ']', got '{}'", c as char)),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => {
                self.literal("true")?;
                Ok(Json::Bool(true))
            }
            b'f' => {
                self.literal("false")?;
                Ok(Json::Bool(false))
            }
            b'n' => {
                self.literal("null")?;
                Ok(Json::Null)
            }
            b'-' | b'0'..=b'9' => self.number(),
            c => Err(format!("unexpected character '{}'", c as char)),
        }
    }
    fn literal(&mut self, lit: &str) -> Result<(), String> {
        if self.bytes.len() - self.pos >= lit.len()
            && &self.bytes[self.pos..self.pos + lit.len()] == lit.as_bytes()
        {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("invalid literal, expected {lit}"))
        }
    }
    fn number(&mut self) -> Result<Json, String> {
        let start = self.pos;
        if self.peek()? == b'-' {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'.' | b'e' | b'E') {
            return Err("non-integer numbers are not part of sprite-clip/1".into());
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "bad number")?;
        text.parse::<i64>()
            .map(Json::Int)
            .map_err(|_| format!("bad integer '{text}'"))
    }
    fn string(&mut self) -> Result<String, String> {
        if self.peek()? != b'"' {
            return Err("expected string".into());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let b = self.peek()?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek()?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'u' => {
                            if self.pos + 4 > self.bytes.len() {
                                return Err("truncated \\u escape".into());
                            }
                            let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                                .map_err(|_| "bad \\u escape")?;
                            let cp = u32::from_str_radix(hex, 16).map_err(|_| "bad \\u escape")?;
                            self.pos += 4;
                            out.push(char::from_u32(cp).ok_or("bad \\u codepoint")?);
                        }
                        _ => return Err("bad escape".into()),
                    }
                }
                _ => {
                    // copy the full UTF-8 sequence for this byte's char
                    let start = self.pos - 1;
                    let len = utf8_len(self.bytes[start]);
                    if start + len > self.bytes.len() {
                        return Err("truncated UTF-8".into());
                    }
                    let s = std::str::from_utf8(&self.bytes[start..start + len])
                        .map_err(|_| "invalid UTF-8 in string")?;
                    out.push_str(s);
                    self.pos = start + len;
                }
            }
        }
    }
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

// ---------------------------------------------------------------- spec
//
// sprite-clip/2 — the filmstrip format. One strip image carries every
// frame of every clip side by side; playback is placement-only: the
// driver re-places a source rectangle of the strip, never re-sends
// image data. (Design input: diagnosis lane v3.1 — per-frame data on
// the wire is the stutter defect, and kitty's native a=f animation
// frames segfault nvim on this stack; the filmstrip is the proven
// cure. One combined strip instead of the prototype's per-direction
// strips: a turn is then just a frame-index change — no image swap,
// no placement delete.)

#[derive(Debug, Clone)]
struct Strip {
    file: String,
    /// kitty image NUMBER (the `I=` key): the terminal assigns the real
    /// image id; every later command addresses the image by number and
    /// acts on the newest image carrying it. Numbers are per-client
    /// choices, not owned ids - two tools may share a number only if
    /// they also share the newest-image rule, so the surface picks 77
    /// and deletes strictly by number, never by sweep.
    image_number: u32,
    frame_w: i64,
    frame_h: i64,
    sha256: String,
}

#[derive(Debug, Clone)]
struct Clip {
    name: String,
    /// global frame indices into the strip, in playback order
    frames: Vec<i64>,
    frame_ms: i64,
}

#[derive(Debug, Clone)]
struct Travel {
    tick_ms: i64,
    cells_per_tick: i64,
    every_n_ticks: i64,
    corridor_cols: i64,
    start_offset: i64,
    right_clip: String,
    left_clip: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // name is record data, surfaced by `hash`
struct Spec {
    name: String,
    strip: Strip,
    clips: Vec<Clip>,
    travel: Option<Travel>,
    /// canonical JSON of the spec with `freeze` removed
    canonical: String,
    freeze: String,
    dir: PathBuf,
}

fn spec_error(msg: impl Into<String>) -> String {
    format!("REFUSED sprite-clip/2: {}", msg.into())
}

/// PNG IHDR dimensions (bytes 16..24, big-endian), with signature check.
fn png_dims(bytes: &[u8]) -> Result<(i64, i64), String> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err("not a PNG".into());
    }
    let w = i64::from(u32::from_be_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19],
    ]));
    let h = i64::from(u32::from_be_bytes([
        bytes[20], bytes[21], bytes[22], bytes[23],
    ]));
    Ok((w, h))
}

fn load_spec(path: &Path) -> Result<Spec, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("cannot read spec {}: {e}", path.display()))?;
    let root = JsonParser::parse(&text).map_err(|e| spec_error(format!("JSON: {e}")))?;
    if root.get("format").and_then(Json::as_str) != Some("sprite-clip/2") {
        return Err(spec_error(
            "format must be \"sprite-clip/2\" (sprite-clip/1 was superseded by the filmstrip format)",
        ));
    }
    let dir = path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let freeze = root
        .get("freeze")
        .and_then(|f| f.get("sha256"))
        .and_then(Json::as_str)
        .ok_or_else(|| spec_error("spec carries no freeze block; run `sprite-surface freeze`"))?
        .to_string();
    // canonical: root without `freeze`
    let mut pairs: Vec<(String, Json)> = Vec::new();
    if let Json::Obj(orig) = &root {
        for (k, v) in orig {
            if k != "freeze" {
                pairs.push((k.clone(), v.clone()));
            }
        }
    }
    let canonical = Json::Obj(pairs).canonical();

    let sj = root
        .get("strip")
        .ok_or_else(|| spec_error("missing 'strip'"))?;
    let strip = Strip {
        file: sj
            .get("file")
            .and_then(Json::as_str)
            .ok_or_else(|| spec_error("strip missing 'file'"))?
            .to_string(),
        image_number: sj
            .get("image_number")
            .and_then(Json::as_int)
            .or_else(|| sj.get("image_id").and_then(Json::as_int))
            .unwrap_or(77) as u32,
        frame_w: sj
            .get("frame_w")
            .and_then(Json::as_int)
            .ok_or_else(|| spec_error("strip missing 'frame_w'"))?,
        frame_h: sj
            .get("frame_h")
            .and_then(Json::as_int)
            .ok_or_else(|| spec_error("strip missing 'frame_h'"))?,
        sha256: sj
            .get("sha256")
            .and_then(Json::as_str)
            .ok_or_else(|| spec_error("strip missing 'sha256'"))?
            .to_string(),
    };
    if strip.frame_w <= 0 || strip.frame_h <= 0 {
        return Err(spec_error("strip frame size must be positive"));
    }
    let clips_json = root
        .get("clips")
        .and_then(Json::as_arr)
        .ok_or_else(|| spec_error("missing 'clips' array"))?;
    if clips_json.is_empty() || clips_json.len() > 8 {
        return Err(spec_error("clips must hold 1..=8 entries"));
    }
    let mut clips = Vec::new();
    let mut total_frames: i64 = 0;
    for cj in clips_json {
        let name = cj
            .get("name")
            .and_then(Json::as_str)
            .ok_or_else(|| spec_error("clip missing 'name'"))?
            .to_string();
        let frames: Vec<i64> = cj
            .get("frames")
            .and_then(Json::as_arr)
            .ok_or_else(|| spec_error(format!("clip '{name}' missing 'frames'")))?
            .iter()
            .filter_map(Json::as_int)
            .collect();
        if frames.is_empty() || frames.len() > 512 {
            return Err(spec_error(format!(
                "clip '{name}' must hold 1..=512 frame indices"
            )));
        }
        let frame_ms = cj.get("frame_ms").and_then(Json::as_int).unwrap_or(100);
        if !(16..=10_000).contains(&frame_ms) {
            return Err(spec_error(format!(
                "clip '{name}' frame_ms {frame_ms} out of range"
            )));
        }
        total_frames += frames.len() as i64;
        clips.push(Clip {
            name,
            frames,
            frame_ms,
        });
    }
    // strip geometry must agree with the clip table
    let strip_bytes = fs::read(dir.join(&strip.file))
        .map_err(|e| spec_error(format!("cannot read strip '{}': {e}", strip.file)))?;
    let (sw, sh) =
        png_dims(&strip_bytes).map_err(|e| spec_error(format!("strip '{}': {e}", strip.file)))?;
    if sh != strip.frame_h || sw != strip.frame_w * total_frames {
        return Err(spec_error(format!(
            "strip is {sw}x{sh}px but spec declares {total_frames} frames of {}x{}",
            strip.frame_w, strip.frame_h
        )));
    }
    for c in &clips {
        for &f in &c.frames {
            if f < 0 || f >= total_frames {
                return Err(spec_error(format!(
                    "clip '{}' frame index {f} outside strip (0..{total_frames})",
                    c.name
                )));
            }
        }
    }
    let travel = root.get("travel").map(|t| Travel {
        tick_ms: t.get("tick_ms").and_then(Json::as_int).unwrap_or(100),
        cells_per_tick: t.get("cells_per_tick").and_then(Json::as_int).unwrap_or(1),
        every_n_ticks: t.get("every_n_ticks").and_then(Json::as_int).unwrap_or(2),
        corridor_cols: t.get("corridor_cols").and_then(Json::as_int).unwrap_or(40),
        start_offset: t.get("start_offset").and_then(Json::as_int).unwrap_or(0),
        right_clip: t
            .get("right_clip")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
        left_clip: t
            .get("left_clip")
            .and_then(Json::as_str)
            .unwrap_or("")
            .to_string(),
    });
    Ok(Spec {
        name: root
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("unnamed")
            .to_string(),
        strip,
        clips,
        travel,
        canonical,
        freeze,
        dir,
    })
}

fn verify_freeze(spec: &Spec) -> Result<(), String> {
    let computed = sha256_hex(spec.canonical.as_bytes());
    if computed != spec.freeze {
        return Err(spec_error(format!(
            "freeze mismatch: spec declares {}, content hashes to {} - the spec changed after freezing",
            spec.freeze, computed
        )));
    }
    let strip_bytes = fs::read(spec.dir.join(&spec.strip.file))
        .map_err(|e| spec_error(format!("cannot read strip: {e}")))?;
    let strip_hash = sha256_hex(&strip_bytes);
    if strip_hash != spec.strip.sha256 {
        return Err(spec_error(format!(
            "strip hash mismatch: spec declares {}, strip hashes to {} - the strip changed after freezing",
            spec.strip.sha256, strip_hash
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------- convert
//
// Build a sprite-clip/2 spec + filmstrip from per-clip frame folders.
// Strip assembly shells out to ImageMagick `magick montage` at convert
// time (present on primo; a build-time tool only - the runtime driver
// stays dependency-free). Frame order: clips in the order given, frames
// sorted by name inside each folder; all frames must share dimensions.

fn list_pngs(dir: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".png") {
            files.push(name);
        }
    }
    files.sort();
    if files.is_empty() {
        return Err(format!("no PNG frames in {}", dir.display()));
    }
    Ok(files)
}

fn convert(
    out: &Path,
    name: &str,
    clip_dirs: &[(String, PathBuf)],
    frame_ms: i64,
) -> Result<String, String> {
    if clip_dirs.is_empty() {
        return Err("convert needs at least one --clip name=dir".into());
    }
    let out_dir = out
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let mut all_frames: Vec<PathBuf> = Vec::new();
    let mut clips_json = Vec::new();
    let mut next_idx: i64 = 0;
    let (mut fw, mut fh) = (0i64, 0i64);
    for (clip_name, dir) in clip_dirs {
        let files = list_pngs(dir)?;
        let mut idxs = Vec::new();
        for f in &files {
            let bytes = fs::read(dir.join(f)).map_err(|e| format!("read {f}: {e}"))?;
            let (w, h) = png_dims(&bytes).map_err(|e| format!("frame {f}: {e}"))?;
            if fw == 0 {
                fw = w;
                fh = h;
            } else if (w, h) != (fw, fh) {
                return Err(format!(
                    "frame {f} is {w}x{h}, expected {fw}x{fh} - all frames must share one canvas"
                ));
            }
            idxs.push(Json::Int(next_idx));
            next_idx += 1;
            all_frames.push(dir.join(f));
        }
        clips_json.push(Json::Obj(vec![
            ("frame_ms".into(), Json::Int(frame_ms)),
            ("frames".into(), Json::Arr(idxs)),
            ("name".into(), Json::Str(clip_name.clone())),
        ]));
    }
    let strip_name = format!("{name}_strip.png");
    let strip_path = out_dir.join(&strip_name);
    let mut cmd = std::process::Command::new("magick");
    cmd.arg("montage")
        .arg("-background")
        .arg("none")
        .arg("-alpha")
        .arg("on");
    for f in &all_frames {
        cmd.arg(f);
    }
    cmd.arg("-tile")
        .arg(format!("{}x1", all_frames.len()))
        .arg("-geometry")
        .arg("+0+0")
        .arg(&strip_path);
    let status = cmd
        .status()
        .map_err(|e| format!("cannot run `magick montage` (convert-time tool): {e}"))?;
    if !status.success() {
        return Err("magick montage failed".into());
    }
    let strip_bytes = fs::read(&strip_path).map_err(|e| e.to_string())?;
    // Spec-compiler ceilings (register M6/M12): ghostty refuses image
    // payloads above ~65 MiB and kitty's per-buffer graphics quota is
    // 320 MB of DECODED data. Refuse at compile time, not at runtime:
    // a strip that cannot stay resident is not a sprite-clip/2.
    const MAX_STRIP_PNG: usize = 65 * 1024 * 1024;
    if strip_bytes.len() > MAX_STRIP_PNG {
        return Err(format!(
            "strip PNG is {} bytes, over the 65 MiB single-payload ceiling (ghostty) - split the clip set",
            strip_bytes.len()
        ));
    }
    let decoded = (fw * all_frames.len() as i64 * fh * 4).max(0) as usize;
    const MAX_STRIP_DECODED: usize = 96 * 1024 * 1024;
    if decoded > MAX_STRIP_DECODED {
        return Err(format!(
            "strip decodes to {} MB resident, over the surface's 96 MB budget (kitty quota is 320 MB per buffer, shared with every other tool) - reduce frames or frame size",
            decoded / (1024 * 1024)
        ));
    }
    let strip_hash = sha256_hex(&strip_bytes);
    let (right, left) = if clip_dirs.len() >= 2 {
        (clip_dirs[0].0.clone(), clip_dirs[1].0.clone())
    } else {
        (clip_dirs[0].0.clone(), clip_dirs[0].0.clone())
    };
    let root = Json::Obj(vec![
        ("clips".into(), Json::Arr(clips_json)),
        ("format".into(), Json::Str("sprite-clip/2".into())),
        ("name".into(), Json::Str(name.into())),
        (
            "strip".into(),
            Json::Obj(vec![
                ("file".into(), Json::Str(strip_name)),
                ("frame_h".into(), Json::Int(fh)),
                ("frame_w".into(), Json::Int(fw)),
                ("image_number".into(), Json::Int(77)),
                ("sha256".into(), Json::Str(strip_hash)),
            ]),
        ),
        (
            "travel".into(),
            Json::Obj(vec![
                ("cells_per_tick".into(), Json::Int(1)),
                ("corridor_cols".into(), Json::Int(40)),
                ("every_n_ticks".into(), Json::Int(2)),
                ("left_clip".into(), Json::Str(left)),
                ("right_clip".into(), Json::Str(right)),
                ("start_offset".into(), Json::Int(0)),
                ("tick_ms".into(), Json::Int(100)),
            ]),
        ),
    ]);
    let freeze = sha256_hex(root.canonical().as_bytes());
    let mut pairs = match root {
        Json::Obj(p) => p,
        _ => unreachable!(),
    };
    pairs.push((
        "freeze".into(),
        Json::Obj(vec![("sha256".into(), Json::Str(freeze.clone()))]),
    ));
    fs::write(out, Json::Obj(pairs).canonical() + "\n").map_err(|e| e.to_string())?;
    Ok(freeze)
}

// ---------------------------------------------------------------- kitty protocol

struct Kitty {
    tty: fs::File,
    bytes_written: u64,
    reply_tail: Vec<u8>,
}

impl Kitty {
    fn open(path: &str) -> Result<Kitty, String> {
        let tty = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("cannot open tty {path}: {e}"))?;
        Ok(Kitty {
            tty,
            bytes_written: 0,
            reply_tail: Vec::new(),
        })
    }
    fn raw(&mut self, data: &[u8]) -> Result<(), String> {
        // tmux: with allow-passthrough on/all, every burst must travel
        // inside the DCS envelope or tmux consumes it silently. Callers
        // only ever pass complete sequences, so per-burst wrapping is
        // well-formed. With passthrough off the driver abstains before
        // opening the tty (run_play), so Some(false) never reaches here.
        if tmux_wrap() == Some(true) {
            let wrapped = tmux_wrap_bytes(data);
            self.tty
                .write_all(&wrapped)
                .map_err(|e| format!("tty write: {e}"))?;
            self.bytes_written += wrapped.len() as u64;
            return Ok(());
        }
        self.tty
            .write_all(data)
            .map_err(|e| format!("tty write: {e}"))?;
        self.bytes_written += data.len() as u64;
        Ok(())
    }
    /// Non-blocking drain of protocol replies (--exclusive mode: the
    /// driver owns the tty and is the only reader). Returns every
    /// complete graphics reply received since the last call.
    fn drain_replies(&mut self) -> Vec<GfxReply> {
        use std::os::unix::io::AsRawFd;
        let fd = self.tty.as_raw_fd();
        let mut out = Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let mut pfd = libc_pollfd {
                fd,
                events: 1,
                revents: 0,
            };
            let rc = unsafe { poll(&mut pfd, 1, 0) };
            if rc <= 0 || pfd.revents & 1 == 0 {
                break;
            }
            match self.tty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => self.reply_tail.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
            if self.reply_tail.len() > 65536 {
                break; // bounded: replies are small; a flood is not ours
            }
        }
        if !self.reply_tail.is_empty() {
            let (replies, tail) = extract_gfx_replies(&self.reply_tail);
            self.reply_tail = tail;
            out.extend(replies);
        }
        out
    }
    fn cmd(&mut self, control: &str, payload: Option<&str>) -> Result<(), String> {
        let mut s = String::with_capacity(64 + payload.map_or(0, |p| p.len()));
        s.push_str("\x1b_G");
        s.push_str(control);
        if let Some(p) = payload {
            s.push(';');
            s.push_str(p);
        }
        s.push_str("\x1b\\");
        self.raw(s.as_bytes())
    }
    /// Transmit one PNG payload under `control_first` (chunked at 4096
    /// b64 chars). q=0 on every chunk: kitty 0.51.1 answers NOTHING for
    /// a q=2 transmit -- not even the assignment OK (measured,
    /// probe-q2 2026-12-19) -- and the assignment reply (terminal id
    /// for our number) is load-bearing: kitty does not resolve I= for
    /// delete commands, so teardown deletes by assigned id (measured,
    /// probe-replies2 2026-12-19). One OK per transmit is the cost.
    fn transmit(&mut self, control_first: &str, png: &[u8]) -> Result<(), String> {
        let b64 = base64_encode(png);
        let bytes = b64.as_bytes();
        let mut pos = 0;
        let mut first = true;
        loop {
            let end = std::cmp::min(pos + 4096, bytes.len());
            let more = if end < bytes.len() { 1 } else { 0 };
            let chunk = std::str::from_utf8(&bytes[pos..end]).map_err(|_| "base64 not utf8")?;
            if first {
                self.cmd(&format!("{control_first},m={more},q=0"), Some(chunk))?;
                first = false;
            } else {
                self.cmd(&format!("m={more},q=0"), Some(chunk))?;
            }
            pos = end;
            if more == 0 {
                break;
            }
        }
        Ok(())
    }
    /// Transmit the filmstrip once (PNG, chunked at 4096 base64 chars,
    /// quiet). No placement is created; no animation frames are used -
    /// cycling is done by placement source-rectangles (see place_frame).
    /// Transmission is the only bulk write the surface ever makes, and
    /// it happens once at startup, from the driver process - never from
    /// the editor's main loop.
    fn transmit_image(&mut self, image_number: u32, png: &[u8]) -> Result<(), String> {
        // Addressed by NUMBER (I=): the terminal assigns the real id and
        // reports it in the OK reply; every later command uses I= too,
        // so the driver never has to learn the assigned id to operate.
        self.transmit(&format!("a=t,f=100,t=d,I={image_number}"), png)
    }
    /// Place (or re-place) one frame of the strip at absolute 1-based
    /// cells: the source rectangle (x = frame offset in the strip)
    /// selects the frame; c/r give the on-screen cell size. C=1: the
    /// cursor is never moved by the placement itself (the CUP that
    /// positions it is wrapped in save/restore). Re-placing the same
    /// (image, placement) pair replaces it in place - this one small
    /// command (~70 bytes) is the entire hot path: frame changes,
    /// travel steps, and turns are all re-places. `off_px` is the
    /// sub-cell offset within the first cell, carried by the kitty
    /// X=/Y= keys and emitted only when non-zero (cure #1 port), so
    /// a cell-aligned placement is byte-identical to the pre-cure
    /// wire form.
    #[allow(clippy::too_many_arguments)] // protocol placement is one flat key set
    fn place_frame(
        &mut self,
        image_number: u32,
        placement_id: u32,
        src_x: i64,
        src_w: i64,
        src_h: i64,
        row: i64,
        col: i64,
        rows: i64,
        cols: i64,
        z: i64,
        off_px: (i64, i64),
        sync2026: bool,
    ) -> Result<(), String> {
        // One buffered burst per placement: save-cursor, CUP, APC,
        // restore-cursor - and, when the terminal negotiated mode 2026,
        // the whole burst inside BSU/ESU so the frame can never tear.
        // q=1: suppress OK replies (the placement stream would flood
        // the input queue) but let ERRORS through - an ENOENT here is
        // the eviction signal the retransmit path depends on.
        let mut burst = Vec::with_capacity(160);
        if sync2026 {
            burst.extend_from_slice(b"\x1b[?2026h");
        }
        burst.extend_from_slice(b"\x1b7");
        burst.extend_from_slice(format!("\x1b[{row};{col}H").as_bytes());
        let off = if off_px == (0, 0) {
            String::new()
        } else {
            format!(",X={},Y={}", off_px.0, off_px.1)
        };
        burst.extend_from_slice(
            format!(
                "\x1b_Ga=p,I={image_number},p={placement_id},x={src_x},y=0,w={src_w},h={src_h},c={cols},r={rows}{off},z={z},C=1,q=1\x1b\\"
            )
            .as_bytes(),
        );
        burst.extend_from_slice(b"\x1b8");
        if sync2026 {
            burst.extend_from_slice(b"\x1b[?2026l");
        }
        self.raw(&burst)
    }
    /// Delete OUR placements: d=i scoped by image number (fallback) or
    /// by assigned id (the form kitty 0.51.1 honours for deletes).
    /// Other tools' images and placements are never touched.
    fn delete_placements(&mut self, image_number: u32) -> Result<(), String> {
        self.cmd(&format!("a=d,d=i,I={image_number},q=1"), None)
    }
    fn delete_placements_id(&mut self, image_id: u32) -> Result<(), String> {
        self.cmd(
            &format!(
                "a=d,d=i,i={image_id},p={placement_id},q=1",
                placement_id = 1
            ),
            None,
        )
    }
    /// Delete OUR image data: by assigned id where known (kitty does
    /// not resolve I= for d=I -- measured no-op, probe-replies2), else
    /// by number as a best effort for terminals that do resolve it.
    fn delete_image(&mut self, image_number: u32) -> Result<(), String> {
        self.cmd(&format!("a=d,d=I,I={image_number},q=1"), None)
    }
    fn delete_image_id(&mut self, image_id: u32) -> Result<(), String> {
        self.cmd(&format!("a=d,d=I,i={image_id},q=1"), None)
    }
    /// Delete ALL placements / image data on the terminal, every
    /// client's included. RESET ONLY: this is the explicit
    /// `sprite-surface reset` command, a user-invoked recovery act -
    /// never part of play startup or teardown. The play path deletes
    /// strictly by image number (register M3): the old design swept
    /// d=a at startup and teardown, which destroyed other tools'
    /// images (yazi, image.nvim, snacks.image are neighbours in the
    /// same terminal) and let any tool reusing number 77 destroy ours.
    /// (Historical note: the sweep was adopted because a targeted
    /// d=i with i=+p= measured as a visual no-op on kitty 0.51.1 in
    /// the prototype probe; the number-scoped d=i,I= form was not in
    /// that probe's matrix. If a terminal ignores it, the placement
    /// delete is re-measured there - the sweep does not come back.)
    fn delete_all_placements(&mut self) -> Result<(), String> {
        self.cmd("a=d,d=a,q=1", None)
    }
    fn delete_all_images(&mut self) -> Result<(), String> {
        self.cmd("a=d,d=A,q=1", None)
    }
}

// ---------------------------------------------------------------- driver

#[derive(Debug, Clone, Copy)]
struct Anchor {
    row: i64,
    col: i64,
    rows: i64,
    cols: i64,
}

/// Triangle-wave travel over the corridor, evaluated in PIXEL space
/// (sprite-overlay cure #1, ported 2026-12-19): the distance is the
/// whole product `tick x cells_per_tick x cell_w / every_n_ticks`
/// under one integer division, so the position is a pure function of
/// the tick (D-1397 determinism) that advances in sub-cell steps
/// instead of dwelling a whole cell per step. Returns the travel
/// position in pixels (start_offset included) and the direction slot
/// (0 = walking right, 1 = walking left). Average speed, cell
/// trajectory, and wave period are unchanged from the pre-cure cell
/// form; only the quantisation is gone.
fn travel_at_px(travel: &Travel, sprite_cols: i64, tick: u64, cell_w: i64) -> (i64, usize) {
    let span_px = (travel.corridor_cols - sprite_cols).max(0) * cell_w.max(1);
    let start_px = travel.start_offset * cell_w.max(1);
    if span_px == 0 || travel.every_n_ticks <= 0 {
        return (start_px, 0);
    }
    let cpt = travel.cells_per_tick.max(1);
    let dist = (tick as i64 * cpt * cell_w.max(1)) / travel.every_n_ticks;
    let period = 2 * span_px;
    let phase = dist.rem_euclid(period);
    if phase <= span_px {
        (start_px + phase, 0)
    } else {
        (start_px + (period - phase), 1)
    }
}

/// The travel position split as the wire needs it: the containing
/// cell (offset from the anchor column) and the sub-cell remainder
/// in pixels — the euclid split the kitty `X=` key carries (the
/// protocol requires the offset to be smaller than the cell it
/// offsets within; the split guarantees it).
fn travel_col_off(travel: &Travel, sprite_cols: i64, tick: u64, cell_w: i64) -> (i64, i64, usize) {
    let (px, dir) = travel_at_px(travel, sprite_cols, tick, cell_w);
    let cw = cell_w.max(1);
    (px.div_euclid(cw), px.rem_euclid(cw), dir)
}

/// The deterministic frame clock: the frame shown at a tick derives
/// from the tick count alone, never from wall time (D-1397).
fn clip_frame(clip: &Clip, tick: u64, tick_ms: u64) -> i64 {
    let ftick = (tick * tick_ms) / (clip.frame_ms as u64);
    clip.frames[(ftick as usize) % clip.frames.len()]
}

struct Log {
    file: Option<fs::File>,
    t0: Instant,
}

impl Log {
    fn line(&mut self, msg: &str) {
        let ms = self.t0.elapsed().as_millis();
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "[{ms:>9}ms] {msg}");
            let _ = f.flush();
        }
        println!("[{ms:>9}ms] {msg}");
    }
}

// TIOCGWINSZ via libc ioctl (no libc crate; the poll FFI below is the
// same pattern). Used only for the abstention checks.
#[repr(C)]
struct Winsize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

unsafe extern "C" {
    fn ioctl(fd: i32, request: i64, ...) -> i32;
}

/// Abstention gate (diagnosis v3.1, requirement 6 + 4): a non-terminal
/// front-end must get NO graphics bytes and a clean, named refusal -
/// never an assertion, never cursor-motion spam.
///
/// Signatures: the tty path is not a terminal at all (ioctl fails: an
/// RPC pipe, a file, /dev/null - embedded Neovide's fd/1 case), or the
/// terminal reports 0x0 pixel geometry (the nested-Neovide degeneration
/// signature). Returns Some(reason) to abstain, None to proceed.
fn abstain_reason(tty_path: &str) -> Option<String> {
    use std::os::unix::io::AsRawFd;
    let f = match fs::OpenOptions::new().read(true).write(true).open(tty_path) {
        Ok(f) => f,
        Err(e) => return Some(format!("cannot open tty {tty_path}: {e}")),
    };
    let mut ws = Winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe { ioctl(f.as_raw_fd(), 0x5413, &mut ws as *mut Winsize) };
    if rc != 0 {
        return Some(format!(
            "{tty_path} is not a terminal (TIOCGWINSZ failed) - no graphics channel; abstaining"
        ));
    }
    if ws.ws_xpixel == 0 || ws.ws_ypixel == 0 {
        return Some(format!(
            "tty pixel geometry is {}x{} - the non-terminal front-end signature; abstaining",
            ws.ws_xpixel, ws.ws_ypixel
        ));
    }
    None
}

/// The terminal's cell size in pixels, from the same TIOCGWINSZ
/// geometry the abstention gate checks: pixel size / grid size.
/// None when the geometry cannot yield a cell — the play path then
/// keeps whole-cell travel (the pre-cure behaviour) and logs the
/// fallback by name.
fn cell_px(tty_path: &str) -> Option<(i64, i64)> {
    use std::os::unix::io::AsRawFd;
    let f = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tty_path)
        .ok()?;
    let mut ws = Winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let rc = unsafe { ioctl(f.as_raw_fd(), 0x5413, &mut ws as *mut Winsize) };
    if rc != 0 || ws.ws_col == 0 || ws.ws_row == 0 || ws.ws_xpixel == 0 || ws.ws_ypixel == 0 {
        return None;
    }
    let w = (ws.ws_xpixel / ws.ws_col) as i64;
    let h = (ws.ws_ypixel / ws.ws_row) as i64;
    if w <= 0 || h <= 0 { None } else { Some((w, h)) }
}

#[allow(clippy::too_many_arguments)]
fn run_play(
    spec_path: &Path,
    tty_path: &str,
    socket_path: &Path,
    mode: &str,
    log_path: Option<&Path>,
    caps_path: Option<&Path>,
    exclusive: bool,
) -> Result<(), String> {
    let spec = load_spec(spec_path)?;
    verify_freeze(&spec)?;
    let log_file = log_path.map(|p| {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .expect("open log file")
    });
    let mut log = Log {
        file: log_file,
        t0: Instant::now(),
    };
    log.line(&format!(
        "SPEC {} hash={} clips={} mode={mode}",
        spec.name,
        spec.freeze,
        spec.clips.len()
    ));

    if let Some(reason) = abstain_reason(tty_path) {
        log.line(&format!("ABSTAIN {reason}"));
        eprintln!("sprite-surface: ABSTAIN {reason}");
        return Ok(());
    }

    // Cell geometry for sub-cell travel (cure #1 port): measured
    // once from the tty; travel is a pure function of the tick and
    // this size for the whole run.
    let (cell_w, _) = match cell_px(tty_path) {
        Some(px) => {
            log.line(&format!("CELL w={} h={}", px.0, px.1));
            px
        }
        None => {
            log.line("CELL unavailable - travel falls back to whole cells");
            (1, 1)
        }
    };

    // tmux (register M1): passthrough off means tmux consumes every
    // graphics sequence silently - the worst failure mode there is.
    // Abstain by name with the remedy; on/all means wrap (Kitty::raw).
    match tmux_wrap() {
        Some(false) => {
            let reason = "inside tmux with allow-passthrough off - graphics sequences would be consumed silently; remedy: tmux set -g allow-passthrough on (or 'all'), then retry";
            log.line(&format!("ABSTAIN {reason}"));
            eprintln!("sprite-surface: ABSTAIN {reason}");
            return Ok(());
        }
        Some(true) => log
            .line("TMUX allow-passthrough on/all - output wrapped in the DCS passthrough envelope"),
        None => {}
    }

    if let Some(parent) = socket_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)
        .map_err(|e| format!("cannot bind control socket {}: {e}", socket_path.display()))?;

    // Control plane: one thread per connection, lines forwarded over a
    // channel. A connection may stay open and send many commands (the
    // bridge keeps one open); an earlier one-shot accept design read a
    // single burst per connection and silently dropped later commands -
    // including `stop`.
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<String>();
    let shared = std::sync::Arc::new(std::sync::Mutex::new((false, 0usize, String::new())));
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let tx = cmd_tx.clone();
                let shared = shared.clone();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    let Ok(clone) = stream.try_clone() else {
                        return;
                    };
                    let mut reader = std::io::BufReader::new(clone);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let l = line.trim().to_string();
                                if l == "state" {
                                    let (ak, wb, cur) = shared
                                        .lock()
                                        .map(|g| (g.0, g.1, g.2.clone()))
                                        .unwrap_or((false, 0, String::new()));
                                    let msg = format!(
                                        "state anchor_known={ak} current={cur} wire_bytes={wb}\n"
                                    );
                                    let _ = stream.write_all(msg.as_bytes());
                                } else if !l.is_empty() {
                                    let _ = tx.send(l);
                                }
                            }
                        }
                    }
                });
            }
        });
    }

    let mut kitty = Kitty::open(tty_path)?;
    // NO startup sweep (register M3): the play path never deletes
    // anything it did not place. Orphans from a crashed session are
    // the explicit `sprite-surface reset` command's business.
    //
    // Capabilities come from probing, never from the terminal's name:
    // --caps file (written by the bridge from TermResponse replies),
    // or a self-probe in --exclusive mode (the driver owns the tty),
    // or - last resort - the environment guess.
    let mut _raw_guard: Option<RawGuard> = None;
    let mut caps = match caps_path {
        Some(p) => Caps::from_file(p)?,
        None => Caps::from_env_guess(),
    };
    if exclusive {
        _raw_guard = RawGuard::new(kitty.tty.as_raw_fd());
        if _raw_guard.is_none() {
            return Err("--exclusive: cannot set raw mode on the tty".into());
        }
        caps = probe_tty(&mut kitty.tty, 700)?;
    }
    log.line(&caps.line());
    if !caps.graphics {
        let reason = "graphics=false (kitty graphics protocol not confirmed by probe) - abstaining";
        log.line(&format!("ABSTAIN {reason}"));
        eprintln!("sprite-surface: ABSTAIN {reason}");
        return Ok(());
    }
    let strip_bytes =
        fs::read(spec.dir.join(&spec.strip.file)).map_err(|e| format!("cannot read strip: {e}"))?;
    let total_frames: usize = spec.clips.iter().map(|c| c.frames.len()).sum();
    let before = kitty.bytes_written;
    kitty.transmit_image(spec.strip.image_number, &strip_bytes)?;
    // Eviction contract (register M6): the strip stays resident only
    // while the terminal's per-buffer quota (kitty: 320 MB decoded,
    // shared) leaves room; unplaced images are evicted first, and
    // scrollback references can keep "deleted" data alive. The surface
    // therefore treats residence as a lease, not a fact: an ENOENT
    // placement reply (heard directly in --exclusive mode, forwarded
    // by the bridge as a `retransmit` socket command otherwise) is
    // the eviction signal and triggers one re-transmit.
    let resident_mb = (spec.strip.frame_w * spec.strip.frame_h * total_frames as i64 * 4) as f64
        / (1024.0 * 1024.0);
    log.line(&format!(
        "TRANSMITTED strip={} image_number={} frames_total={} wire_bytes={} resident_decoded_mb={resident_mb:.1}",
        spec.strip.file,
        spec.strip.image_number,
        total_frames,
        kitty.bytes_written - before
    ));
    let mut retransmits: u32 = 0;
    let mut last_retransmit: Option<Instant> = None;
    // The terminal-assigned image id for our number, learned from the
    // transmit assignment reply (exclusive drain, or the bridge's
    // `imageid` forward). Teardown deletes by this id: kitty does not
    // resolve I= for deletes.
    let mut assigned_id: Option<u32> = None;

    // direction mapping: travel slot 0 walks right, slot 1 walks left.
    let idx_of = |want: &str, fallback: usize| -> usize {
        spec.clips
            .iter()
            .position(|c| c.name == want)
            .unwrap_or(fallback)
    };
    let (right_idx, left_idx) = match &spec.travel {
        Some(t) => (
            idx_of(&t.right_clip, 0),
            idx_of(&t.left_clip, usize::min(1, spec.clips.len() - 1)),
        ),
        None => (0, 0),
    };
    log.line(&format!(
        "DIRECTION right_clip={} left_clip={}",
        spec.clips[right_idx].name, spec.clips[left_idx].name
    ));

    let mut anchor = Anchor {
        row: 1,
        col: 1,
        rows: 1,
        cols: 1,
    };
    let mut anchor_known = false;
    let placement_id = 1u32;
    let z = 5;
    let mut current: Option<(i64, i64, i64)> = None; // (global frame idx, col, off px)
    let mut stopped = false;

    let tick_ms = spec
        .travel
        .as_ref()
        .map(|t| t.tick_ms)
        .unwrap_or(100)
        .max(16) as u64;
    let mut tick: u64 = 0;
    let mut last_tick = Instant::now();

    while !stopped {
        // control commands (channel drain; see listener setup)
        while let Ok(line) = cmd_rx.try_recv() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                ["anchor", r, c, rows, cols] => {
                    anchor = Anchor {
                        row: r.parse().unwrap_or(1),
                        col: c.parse().unwrap_or(1),
                        rows: rows.parse().unwrap_or(1),
                        cols: cols.parse().unwrap_or(1),
                    };
                    anchor_known = true;
                    current = None; // force re-place at new anchor
                    log.line(&format!(
                        "ANCHOR row={} col={} rows={} cols={}",
                        anchor.row, anchor.col, anchor.rows, anchor.cols
                    ));
                }
                ["stop"] => {
                    stopped = true;
                    log.line("STOP received");
                }
                ["retransmit"] | ["enoent"] => {
                    let now = Instant::now();
                    if retransmits < 8
                        && last_retransmit
                            .map(|t| now.duration_since(t) >= Duration::from_millis(1000))
                            .unwrap_or(true)
                    {
                        last_retransmit = Some(now);
                        retransmits += 1;
                        match kitty.transmit_image(spec.strip.image_number, &strip_bytes) {
                            Ok(()) => {
                                current = None;
                                log.line(&format!(
                                    "EVICT retransmit #{retransmits} (image number {})",
                                    spec.strip.image_number
                                ));
                            }
                            Err(e) => log.line(&format!("WARN retransmit: {e}")),
                        }
                    } else {
                        log.line("EVICT retransmit suppressed (cooldown or cap)");
                    }
                }
                ["reanchor"] => {
                    current = None;
                    log.line("REANCHOR (bridge-forwarded)");
                }
                ["imageid", id] => {
                    assigned_id = id.parse().ok().or(assigned_id);
                    log.line(&format!("IMAGEID assigned id={id} (bridge-forwarded)"));
                }
                _ => {
                    log.line(&format!("UNKNOWN command: {line}"));
                }
            }
        }
        if let Ok(mut g) = shared.lock() {
            g.0 = anchor_known;
            g.1 = kitty.bytes_written as usize;
            g.2 = format!("{current:?}");
        }
        if stopped {
            break;
        }
        // --exclusive: hear the terminal directly. An ENOENT here is
        // an eviction: re-transmit once (cooldown + cap above).
        if exclusive {
            for reply in kitty.drain_replies() {
                match reply {
                    GfxReply::Enoent { .. } => {
                        let now = Instant::now();
                        if retransmits < 8
                            && last_retransmit
                                .map(|t| now.duration_since(t) >= Duration::from_millis(1000))
                                .unwrap_or(true)
                        {
                            last_retransmit = Some(now);
                            retransmits += 1;
                            match kitty.transmit_image(spec.strip.image_number, &strip_bytes) {
                                Ok(()) => {
                                    current = None;
                                    log.line(&format!(
                                        "EVICT retransmit #{retransmits} (image number {})",
                                        spec.strip.image_number
                                    ));
                                }
                                Err(e) => log.line(&format!("WARN retransmit: {e}")),
                            }
                        } else {
                            log.line("EVICT retransmit suppressed (cooldown or cap)");
                        }
                    }
                    GfxReply::Ok { id, number } => {
                        if let Some(id) = id {
                            assigned_id = Some(id);
                            log.line(&format!(
                                "IMAGEID assigned id={id} number={}",
                                number.map(|n| n.to_string()).unwrap_or_else(|| "-".into())
                            ));
                        }
                    }
                    GfxReply::Other(m) => log.line(&format!("REPLY {m}")),
                }
            }
        }
        // placement tick: frame cycling + travel are the same re-place
        if last_tick.elapsed() >= Duration::from_millis(tick_ms) {
            last_tick = Instant::now();
            tick += 1;
            if anchor_known {
                let (off_cells, off_px, dir) = match &spec.travel {
                    Some(t) => travel_col_off(t, anchor.cols, tick, cell_w),
                    None => (0, 0, 0),
                };
                let clip = &spec.clips[if dir == 0 { right_idx } else { left_idx }];
                // deterministic frame clock: derived from the tick count,
                // never from wall time (D-1397)
                let frame = clip_frame(clip, tick, tick_ms);
                let col = anchor.col + off_cells;
                if current != Some((frame, col, off_px)) {
                    if let Err(e) = kitty.place_frame(
                        spec.strip.image_number,
                        placement_id,
                        frame * spec.strip.frame_w,
                        spec.strip.frame_w,
                        spec.strip.frame_h,
                        anchor.row,
                        col,
                        anchor.rows,
                        anchor.cols,
                        z,
                        (off_px, 0),
                        caps.sync2026,
                    ) {
                        log.line(&format!("WARN place_frame: {e}"));
                    } else {
                        log.line(&format!(
                            "PLACE tick={tick} frame={frame} col={col} off={off_px} wire_bytes_total={}",
                            kitty.bytes_written
                        ));
                        current = Some((frame, col, off_px));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }

    // Teardown deletes OUR placements and OUR image data - by
    // assigned id where known (the only delete forms kitty 0.51.1
    // honours), else by number with a warning. Nothing else on the
    // terminal is touched.
    match assigned_id {
        Some(id) => {
            if let Err(e) = kitty.delete_placements_id(id) {
                log.line(&format!("WARN teardown delete_placements_id: {e}"));
            }
            if let Err(e) = kitty.delete_image_id(id) {
                log.line(&format!("WARN teardown delete_image_id: {e}"));
            }
        }
        None => {
            log.line(
                "WARN teardown: assigned image id unknown (no assignment reply heard); deleting by number - kitty 0.51.1 does not resolve I= for deletes, so the image data may stay resident until the terminal exits",
            );
            if let Err(e) = kitty.delete_placements(spec.strip.image_number) {
                log.line(&format!("WARN teardown delete_placements: {e}"));
            }
            if let Err(e) = kitty.delete_image(spec.strip.image_number) {
                log.line(&format!("WARN teardown delete_image: {e}"));
            }
        }
    }
    log.line(&format!(
        "TEARDOWN own placements + image deleted (number {}); total wire_bytes={}",
        spec.strip.image_number, kitty.bytes_written
    ));
    let _ = fs::remove_file(socket_path);
    Ok(())
}

// ---------------------------------------------------------------- probe

/// Send the probe burst on an already-open tty (raw mode is the
/// caller's job) and collect replies until the DA1 reply lands or the
/// deadline passes. Burst order per the kitty docs: support query
/// first (a graphics reply before the DA reply proves the protocol),
/// then one `e=` feature query per capability, DECRQM for mode 2026,
/// DA1 last as the terminator.
fn probe_tty(tty: &mut fs::File, wait_ms: u64) -> Result<Caps, String> {
    let burst: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b_Ga=q,i=32,e=T,U=1,C=1\x1b\\\x1b_Ga=q,i=33,e=f\x1b\\\x1b_Ga=q,i=34,e=a\x1b\\\x1b_Ga=q,i=35,e=c\x1b\\\x1b[?2026$p\x1b[c";
    let burst = if tmux_wrap() == Some(true) {
        tmux_wrap_bytes(burst)
    } else {
        burst.to_vec()
    };
    tty.write_all(&burst).map_err(|e| e.to_string())?;
    let fd = tty.as_raw_fd();
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut buf = [0u8; 512];
    while Instant::now() < deadline {
        let mut pfd = libc_pollfd {
            fd,
            events: 1,
            revents: 0,
        };
        let rc = unsafe { poll(&mut pfd, 1, 50) };
        if rc > 0 && pfd.revents & 1 != 0 {
            match tty.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    // DA1 reply (ESC [ ? ... c) is the terminator: once
                    // it has fully arrived, every earlier reply is in.
                    if out.windows(2).any(|w| w == b"?6") && out.ends_with(b"c") {
                        break;
                    }
                    if out.contains(&0x1b) && out.ends_with(b"c") && out.len() > 4 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    Ok(caps_from_replies(&out))
}

fn run_probe(tty_path: &str) -> Result<String, String> {
    if tmux_wrap().is_some() {
        return Ok(
            "tmux detected: the outer terminal's replies are consumed by tmux, so a pane cannot probe it. Probe from outside tmux, or treat caps as unknown (the play path abstains when allow-passthrough is off and wraps when it is on)."
                .into(),
        );
    }
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tty_path)
        .map_err(|e| format!("cannot open tty {tty_path}: {e}"))?;
    let fd = tty.as_raw_fd();
    let _raw = RawGuard::new(fd).ok_or("cannot set raw mode on the tty (not a terminal?)")?;
    let caps = probe_tty(&mut tty, 1200)?;
    Ok(caps.line())
}

#[repr(C)]
struct libc_pollfd {
    fd: i32,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn poll(fds: *mut libc_pollfd, nfds: u64, timeout: i32) -> i32;
}

// ---------------------------------------------------------------- main

fn usage() -> &'static str {
    "sprite-surface — estate terminal sprite presentation layer\n\
     \n\
     usage:\n\
     \x20 sprite-surface hash <spec.json>\n\
     \x20 sprite-surface convert <out.spec.json> --name N --clip name=dir [--clip name=dir] [--frame-ms N]\n\
     \x20 sprite-surface freeze <spec.json>            (refresh strip hash + rewrite freeze block)\n\
     \x20 sprite-surface play <spec.json> --tty <pts> --socket <path> --mode float [--log <path>] [--caps <file>] [--exclusive]\n\
     \x20 sprite-surface probe --tty <path>             (feature-query a bare terminal)\n\
     \x20 sprite-surface reset --tty <path>             (explicit recovery: sweep ALL placements + image data on the terminal)\n\
     \x20 sprite-surface stop --socket <path>\n"
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result: Result<String, String> = (|| match args.first().map(|s| s.as_str()) {
        Some("hash") => {
            let spec = load_spec(Path::new(&args[1]))?;
            verify_freeze(&spec)?;
            Ok(format!("{} {}", spec.name, spec.freeze))
        }
        Some("convert") => {
            let frame_ms = arg_value(&args, "--frame-ms")
                .and_then(|v| v.parse().ok())
                .unwrap_or(100);
            let name = arg_value(&args, "--name").unwrap_or_else(|| "sprite".into());
            let mut clip_dirs: Vec<(String, PathBuf)> = Vec::new();
            let mut i = 0;
            while i < args.len() {
                if args[i] == "--clip" {
                    let spec_arg = args.get(i + 1).ok_or("--clip needs name=dir")?;
                    let (n, d) = spec_arg.split_once('=').ok_or("--clip needs name=dir")?;
                    clip_dirs.push((n.to_string(), PathBuf::from(d)));
                    i += 1;
                }
                i += 1;
            }
            let hash = convert(Path::new(&args[1]), &name, &clip_dirs, frame_ms)?;
            Ok(format!("froze spec {} -> {}", hash, args[1]))
        }
        Some("freeze") => {
            let path = Path::new(&args[1]);
            let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
            let mut root = JsonParser::parse(&text).map_err(|e| e.to_string())?;
            let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            // refresh the strip hash from the strip bytes, then freeze
            let strip_file = root
                .get("strip")
                .and_then(|s| s.get("file"))
                .and_then(Json::as_str)
                .ok_or("spec has no strip.file")?
                .to_string();
            let strip_bytes = fs::read(dir.join(&strip_file)).map_err(|e| e.to_string())?;
            let strip_hash = sha256_hex(&strip_bytes);
            if let Json::Obj(pairs) = &mut root {
                for (k, v) in pairs.iter_mut() {
                    if k == "strip"
                        && let Json::Obj(sp) = v
                    {
                        sp.retain(|(kk, _)| kk != "sha256");
                        sp.push(("sha256".into(), Json::Str(strip_hash.clone())));
                    }
                }
            }
            let mut pairs: Vec<(String, Json)> = Vec::new();
            if let Json::Obj(orig) = &root {
                for (k, v) in orig {
                    if k != "freeze" {
                        pairs.push((k.clone(), v.clone()));
                    }
                }
            }
            let hash = sha256_hex(Json::Obj(pairs).canonical().as_bytes());
            if let Json::Obj(pairs) = &mut root {
                pairs.retain(|(k, _)| k != "freeze");
                pairs.push((
                    "freeze".into(),
                    Json::Obj(vec![("sha256".into(), Json::Str(hash.clone()))]),
                ));
            }
            fs::write(path, root.canonical() + "\n").map_err(|e| e.to_string())?;
            Ok(format!("froze {hash}"))
        }
        Some("play") => {
            let tty = arg_value(&args, "--tty").ok_or("--tty required")?;
            let socket = arg_value(&args, "--socket").ok_or("--socket required")?;
            let mode = arg_value(&args, "--mode").unwrap_or_else(|| "float".into());
            if mode != "float" {
                return Err(format!(
                    "unknown --mode {mode} (sprite-clip/2 ships the float anchor only; the placeholder anchor is not implemented in this build - it renders on kitty 0.51.1 per the 2026-12-19 retest, see RECORD addendum)"
                ));
            }
            let log = arg_value(&args, "--log").map(PathBuf::from);
            let caps_file = arg_value(&args, "--caps").map(PathBuf::from);
            let exclusive = args.iter().any(|a| a == "--exclusive");
            run_play(
                Path::new(&args[1]),
                &tty,
                Path::new(&socket),
                &mode,
                log.as_deref(),
                caps_file.as_deref(),
                exclusive,
            )?;
            Ok("play: clean stop".into())
        }
        Some("probe") => {
            let tty = arg_value(&args, "--tty").ok_or("--tty required")?;
            let replies = run_probe(&tty)?;
            if let Some(out) = arg_value(&args, "--out") {
                fs::write(&out, format!("{replies}\n")).map_err(|e| e.to_string())?;
            }
            Ok(replies)
        }
        Some("reset") => {
            // Explicit user-invoked recovery ONLY: sweep every client's
            // placements and image data off the terminal. This is the
            // one surviving home of the d=a / d=A sweeps (register M3).
            let tty = arg_value(&args, "--tty").ok_or("--tty required")?;
            if tmux_wrap() == Some(false) {
                return Err("inside tmux with allow-passthrough off - reset cannot reach the terminal; remedy: tmux set -g allow-passthrough on".into());
            }
            let mut kitty = Kitty::open(&tty)?;
            kitty.delete_all_placements()?;
            kitty.delete_all_images()?;
            Ok(format!(
                "reset: all placements + image data swept on {tty} ({} bytes)",
                kitty.bytes_written
            ))
        }
        Some("stop") => {
            let socket = arg_value(&args, "--socket").ok_or("--socket required")?;
            let mut stream = UnixStream::connect(&socket)
                .map_err(|e| format!("cannot reach driver at {socket}: {e}"))?;
            stream.write_all(b"stop\n").map_err(|e| e.to_string())?;
            Ok("stop sent".into())
        }
        _ => Err(usage().to_string()),
    })();
    match result {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("sprite-surface: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let long = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&long),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn base64_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobarbaz"), "Zm9vYmFyYmF6");
    }

    #[test]
    fn travel_triangle_wave() {
        let t = Travel {
            tick_ms: 100,
            cells_per_tick: 1,
            every_n_ticks: 2,
            corridor_cols: 40,
            start_offset: 0,
            right_clip: "walk_r".into(),
            left_clip: "walk_l".into(),
        };
        // sprite 30 cols wide -> span 10 cells = 100 px at 10 px
        // cells; the pixel form walks the same triangle the cell
        // form did (0..100 px rising, then falling)
        assert_eq!(travel_at_px(&t, 30, 0, 10), (0, 0));
        assert_eq!(travel_at_px(&t, 30, 20, 10), (100, 0));
        assert_eq!(travel_at_px(&t, 30, 22, 10), (90, 1));
        assert_eq!(travel_at_px(&t, 30, 40, 10), (0, 0));
        // sub-cell steps: one tick is half a cell at this rate,
        // where the cell form dwelled two ticks per step
        assert_eq!(travel_at_px(&t, 30, 1, 10), (5, 0));
        assert_eq!(travel_at_px(&t, 30, 3, 10), (15, 0));
        // the euclid split: containing cell + remainder for the X= key
        assert_eq!(travel_col_off(&t, 30, 1, 10), (0, 5, 0));
        assert_eq!(travel_col_off(&t, 30, 2, 10), (1, 0, 0));
        assert_eq!(travel_col_off(&t, 30, 3, 10), (1, 5, 0));
        // twin-run determinism: same tick, same decision
        assert_eq!(
            travel_at_px(&t, 30, 12345, 10),
            travel_at_px(&t, 30, 12345, 10)
        );
    }

    #[test]
    fn place_stream_travel_advances_subcell_every_tick() {
        // The fold's travel acceptance (added with the cure #1 port,
        // 2026-12-19): the PLACE stream the play loop emits for the
        // walk fixture must show sub-cell progression — position
        // advancing every tick with no 2-tick dwell — while the
        // frame clock keeps its pre-cure cadence (frame a function
        // of the tick alone, one step per tick at frame_ms ==
        // tick_ms). The stream below is built from the same three
        // decisions the loop makes per tick (travel_col_off,
        // clip_frame, the PLACE line's own fields).
        let travel = Travel {
            tick_ms: 100,
            cells_per_tick: 1,
            every_n_ticks: 2,
            corridor_cols: 40,
            start_offset: 0,
            right_clip: "walk_r".into(),
            left_clip: "walk_l".into(),
        };
        let clips = [
            Clip {
                name: "walk_r".into(),
                frames: (0..8).collect(),
                frame_ms: 100,
            },
            Clip {
                name: "walk_l".into(),
                frames: (8..16).collect(),
                frame_ms: 100,
            },
        ];
        let (anchor_col, anchor_cols, cell_w, tick_ms) = (5i64, 27i64, 10i64, 100u64);
        let mut lines = Vec::new();
        for tick in 0..48u64 {
            let (off_cells, off_px, dir) = travel_col_off(&travel, anchor_cols, tick, cell_w);
            let frame = clip_frame(&clips[dir], tick, tick_ms);
            let col = anchor_col + off_cells;
            lines.push(format!(
                "PLACE tick={tick} frame={frame} col={col} off={off_px}"
            ));
        }
        let field = |l: &str, key: &str| -> i64 {
            l.split_whitespace()
                .find_map(|tok| tok.strip_prefix(key))
                .unwrap()
                .parse()
                .unwrap()
        };
        let pos: Vec<i64> = lines
            .iter()
            .map(|l| field(l, "col=") * cell_w + field(l, "off="))
            .collect();
        // no dwell anywhere in the run: every tick moves the position
        for w in pos.windows(2) {
            assert_ne!(w[0], w[1], "2-tick dwell in PLACE stream: {lines:?}");
        }
        // the step is the authored half-cell: |delta| == 5 px per tick
        for w in pos.windows(2) {
            assert_eq!((w[1] - w[0]).abs(), 5, "non-uniform step: {lines:?}");
        }
        // sub-cell positions really occur (the pre-cure stream had none)
        assert!(lines.iter().any(|l| l.contains("off=5")), "{lines:?}");
        // corridor ends: 50 px at the anchor, span end 180 px at tick 26
        assert_eq!(pos[0], 50);
        assert_eq!(pos[26], 180);
        // frame cadence unchanged: right clip frames 0..8 one per
        // tick, wrapping at 8; the left clip answers after the turn
        let frames: Vec<i64> = lines.iter().map(|l| field(l, "frame=")).collect();
        assert_eq!(&frames[..8], &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(frames[8], 0);
        assert!(
            (8..16).contains(&frames[27]),
            "left clip after turn: {lines:?}"
        );
    }

    #[test]
    fn gfx_reply_parsing() {
        // assignment reply: terminal-assigned id + our number
        let (replies, tail) = extract_gfx_replies(b"\x1b_Gi=1048576,I=77;OK\x1b\\");
        assert_eq!(tail.len(), 0);
        assert_eq!(
            replies,
            vec![GfxReply::Ok {
                id: Some(1048576),
                number: Some(77)
            }]
        );
        // eviction signal on a placement
        let (replies, _) = extract_gfx_replies(b"\x1b_Gi=1048576;ENOENT: no such image\x1b\\");
        assert_eq!(replies, vec![GfxReply::Enoent { id: Some(1048576) }]);
        // partial reply stays in the tail
        let (replies, tail) = extract_gfx_replies(b"\x1b_Gi=31;O");
        assert!(replies.is_empty());
        assert_eq!(tail, b"\x1b_Gi=31;O".to_vec());
    }

    #[test]
    fn caps_from_feature_replies() {
        // kitty-shaped: support OK + placeholder/cursor reply + anim f/a,
        // no compose reply, DECRQM says mode 2026 is supported (1)
        let raw = b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32,e=T,U=1,C=1;OK\x1b\\\x1b_Gi=33,e=f;OK\x1b\\\x1b_Gi=34,e=a;OK\x1b\\\x1b[?2026;1$y\x1b[?62;22c";
        let c = caps_from_replies(raw);
        assert!(c.graphics && c.placeholders && c.cursor_policy);
        assert!(c.anim_load && c.anim_control && !c.anim_compose);
        assert!(c.sync2026);
        // ghostty-1.4-shaped placeholder gap: e=T reply without U=1
        let raw2 = b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=32,e=T,C=1;OK\x1b\\\x1b[?62c";
        let c2 = caps_from_replies(raw2);
        assert!(c2.graphics && !c2.placeholders && c2.cursor_policy && !c2.sync2026);
    }

    #[test]
    fn tmux_envelope_doubles_escapes() {
        let wrapped = tmux_wrap_bytes(b"\x1b_Ga=d\x1b\\");
        assert!(wrapped.starts_with(b"\x1bPtmux;"));
        assert!(wrapped.ends_with(b"\x1b\\"));
        // the inner ESC before _G is doubled; the trailing ST's ESC too
        assert!(wrapped.windows(4).any(|w| w == b"\x1b\x1b_G"));
    }

    #[test]
    fn json_roundtrip_canonical() {
        let v = JsonParser::parse("{\"b\":1,\"a\":[1,2,{\"z\":\"x\"}]}").unwrap();
        assert_eq!(v.canonical(), "{\"a\":[1,2,{\"z\":\"x\"}],\"b\":1}");
    }
}
