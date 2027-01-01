use mote::json as j;

/// One block of a tool result. Image data is raw bytes, not base64 or a data URL.
pub enum Content {
    Text(String),
    Image { mime: &'static str, data: Vec<u8> },
}

pub struct ToolResult {
    text: Vec<u8>,
    structured: bool,
    failed: bool,
    extra: Option<Box<dyn ExtraContent>>,
}

trait ExtraContent: Send + Sync {
    fn write(self: Box<Self>, o: &mut Vec<u8>, fallback: &[u8]);
}
struct Image {
    mime: &'static str,
    base64: String,
}
impl ExtraContent for Image {
    fn write(self: Box<Self>, o: &mut Vec<u8>, fallback: &[u8]) {
        text(o, fallback);
        o.extend_from_slice(br#",{"type":"image","mimeType":"#);
        j::str(o, self.mime.as_bytes());
        o.extend_from_slice(br#","data":"#);
        j::str(o, self.base64.as_bytes());
        o.push(b'}');
    }
}

struct Blocks(Vec<Content>);
impl ExtraContent for Blocks {
    fn write(self: Box<Self>, o: &mut Vec<u8>, _fallback: &[u8]) {
        write_blocks(self.0, o);
    }
}

impl ToolResult {
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            text: s.into().into_bytes(),
            structured: false,
            failed: false,
            extra: None,
        }
    }
    /// A JSON object, sent as structuredContent and, for older clients, as text.
    pub fn json(object: Vec<u8>) -> Self {
        Self {
            text: object,
            structured: true,
            failed: false,
            extra: None,
        }
    }
    /// A failure the model can read and act on.
    pub fn error(s: impl Into<String>) -> Self {
        Self {
            failed: true,
            ..Self::text(s)
        }
    }
    /// Marks any result as a failure and keeps its content, for example a JSON object that says what went wrong.
    pub fn failed(mut self) -> Self {
        self.failed = true;
        self
    }
    /// Returns unstructured content in exactly this order. A tool with an output schema must use json instead.
    pub fn content(blocks: Vec<Content>) -> Self {
        Self {
            text: Vec::new(),
            structured: false,
            failed: false,
            extra: Some(Box::new(Blocks(blocks))),
        }
    }
    /// Adds or replaces the image next to a text or JSON result. Supply standard padded base64, without a data URL prefix.
    pub fn with_image(mut self, mime: &'static str, base64: String) -> Self {
        self.extra = Some(Box::new(Image { mime, base64 }));
        self
    }

    pub(super) fn structured(&self) -> bool {
        self.structured
    }

    pub(super) fn valid(&self, expects_json: bool) -> bool {
        if self.structured {
            self.text.trim_ascii_start().first() == Some(&b'{') && j::valid(&self.text)
        } else {
            !expects_json || self.failed
        }
    }

    pub(super) fn write(self, o: &mut Vec<u8>) {
        o.extend_from_slice(b"\"content\":[");
        if let Some(extra) = self.extra {
            extra.write(o, &self.text)
        } else {
            text(o, &self.text)
        }
        o.push(b']');
        if self.structured {
            o.extend_from_slice(b",\"structuredContent\":");
            o.extend_from_slice(&self.text)
        }
        o.extend_from_slice(if self.failed {
            b",\"isError\":true}}"
        } else {
            b",\"isError\":false}}"
        });
    }
}

fn text(o: &mut Vec<u8>, s: &[u8]) {
    o.extend_from_slice(br#"{"type":"text","text":"#);
    j::str(o, s);
    o.push(b'}');
}
fn image(o: &mut Vec<u8>, mime: &str) {
    o.extend_from_slice(br#"{"type":"image","mimeType":"#);
    j::str(o, mime.as_bytes());
    o.extend_from_slice(br#","data":"#);
}
// Match the JSON escape widths so a long caption cannot make the Vec grow after an image.
fn string_len(s: &str) -> usize {
    2 + s
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' => 2,
            0..=31 => 6,
            _ => 1,
        })
        .sum::<usize>()
}

fn write_blocks(blocks: Vec<Content>, o: &mut Vec<u8>) {
    // Reserve room once, including separators and the JSON and SSE trailers.
    let size = blocks
        .iter()
        .map(|b| match b {
            Content::Text(s) => 24 + string_len(s),
            Content::Image { mime, data } => 40 + string_len(mime) + data.len().div_ceil(3) * 4,
        })
        .sum::<usize>();
    o.reserve(size + 32);
    for (i, b) in blocks.into_iter().enumerate() {
        if i != 0 {
            o.push(b',')
        }
        match b {
            Content::Text(s) => text(o, s.as_bytes()),
            Content::Image { mime, data } => {
                image(o, mime);
                o.push(b'"');
                base64(o, &data);
                o.extend_from_slice(b"\"}");
            }
        }
    }
}

fn base64(o: &mut Vec<u8>, bytes: &[u8]) {
    const B: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let encode = |a: u8, b: u8, c: u8| {
        [
            B[(a >> 2) as usize],
            B[((a & 3) << 4 | b >> 4) as usize],
            B[((b & 15) << 2 | c >> 6) as usize],
            B[(c & 63) as usize],
        ]
    };
    let (chunks, last) = bytes.as_chunks::<3>();
    for &[a, b, c] in chunks {
        o.extend_from_slice(&encode(a, b, c));
    }
    if let Some(&a) = last.first() {
        let mut tail = encode(a, last.get(1).copied().unwrap_or(0), 0);
        tail[3] = b'=';
        if last.len() == 1 {
            tail[2] = b'='
        }
        o.extend_from_slice(&tail);
    }
}
