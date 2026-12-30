//! Text from vendors and phones, made safe to show: [`visible`] for text a person consents to,
//! which drops nothing, and [`Sanitizer`] for replies and tool output, which strips what a
//! terminal would act on or show as nothing.
use std::fmt::Write as _;

/// A Unicode format character (category `Cf`) that a terminal shows as
/// nothing or uses to reorder text: the bidirectional controls, the
/// zero-width characters, the soft hyphen, the byte-order mark, the tag
/// characters and the like. Text with one can show something other than
/// what it is.
#[must_use]
pub fn invisible(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// A Unicode `Default_Ignorable_Code_Point`: a character a terminal may draw as nothing (the
/// zero-width and bidirectional controls, variation selectors, the Hangul fillers, the tag
/// characters and the like), so text with one can look like text without it.
fn default_ignorable(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// A format character (Cf) that is not default-ignorable: the Arabic and Syriac number and
/// abbreviation marks, the interlinear annotation marks, the Kaithi number signs and the Egyptian
/// hieroglyph format controls. Some draw as nothing; the rest cost nothing escaped.
fn other_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0600..=0x0605
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
    )
}

/// A character text a person consents to never shows as itself: a control character (Cc: C0,
/// DEL, C1), a line or paragraph separator, a default-ignorable character, or any other format
/// character (Cf). The phone's consent rule escapes the same set.
#[must_use]
pub fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}')
        || default_ignorable(c)
        || other_format(c)
}

/// `c` as text that shows it: itself, or for a [`hidden`] character its escaped token, lower-case
/// hex without padding, as `\u{9d}`.
fn push_shown(out: &mut String, c: char) {
    if hidden(c) {
        let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
    } else {
        out.push(c);
    }
}

/// Text a person consents to (an approval, the pairing question, a workflow's trust prompt), as
/// it is safe to show: no character is dropped, and every [`hidden`] one, line breaks included,
/// is drawn as its escaped token (`\u{9d}`).
#[must_use]
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        push_shown(&mut out, c);
    }
    out
}

/// Like [`visible`], keeping each line break (`\n`) as a line break: a command's lines.
#[must_use]
pub fn visible_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\n' {
            out.push(c);
        } else {
            push_shown(&mut out, c);
        }
    }
    out
}

/// The length of the escaped token at the start of `text` (`\u{9d}`: one to six hex digits in
/// braces), as [`visible`] writes one; text that only looks like a token counts too.
fn token_at(text: &str) -> Option<usize> {
    let hex = text.strip_prefix("\\u{")?;
    let digits = hex.bytes().take_while(u8::is_ascii_hexdigit).count();
    ((1..=6).contains(&digits) && hex[digits..].starts_with('}')).then_some(3 + digits + 1)
}

/// Whether `inside` (what a pair of brackets holds) is a count of blank runs as the terminal
/// interface draws one: units separated by single spaces, each a `␠` or a token
/// ([`token_at`]), and each with a `×N` count or none (`␠×100 \u{a0}×100`).
fn is_count(inside: &str) -> bool {
    !inside.is_empty()
        && inside.split(' ').all(|part| {
            let unit = match part.strip_prefix('␠') {
                Some(rest) => rest,
                None => token_at(part).map_or("x", |len| &part[len..]),
            };
            unit.is_empty()
                || unit
                    .strip_prefix('×')
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// Where to cut consent text (made by [`visible`], perhaps with the interface's counts) at or
/// before byte `end`: `end` itself, moved back to a character boundary, and then to before an
/// escaped token (`\u{202e}`) or a bracketed count (`[␠×9]`, `[␠×100 \u{a0}×100]`) that `end`
/// falls inside, so a clip never leaves part of one, which would read as other text.
#[must_use]
pub fn cut_at(text: &str, end: usize) -> usize {
    let mut end = end.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // A token is at most ten bytes: `\u{` and six digits and `}`.
    if let Some(start) = (end.saturating_sub(9)..end).find(|&at| {
        text.is_char_boundary(at) && token_at(&text[at..]).is_some_and(|len| at + len > end)
    }) {
        end = start;
    }
    if let Some(open) = text[..end].rfind('[')
        && !text[open..end].contains(']')
        && let Some(close) = text[end..].find(']')
        && is_count(&text[open + 1..end + close])
    {
        end = open;
    }
    end
}

/// A character a JSON line writes as a `\uXXXX` escape, though JSON allows it raw: a C1 control
/// (U+0080–U+009F, which some terminals act on), a bidirectional control, or U+2028/U+2029.
fn json_escaped(c: char) -> bool {
    matches!(
        c,
        '\u{80}'..='\u{9f}'
            | '\u{61c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Rewrites the JSON in `out` from `start` on with each C1 control (U+0080–U+009F),
/// bidirectional control and U+2028/U+2029 as a `\uXXXX` escape. The value it decodes to is
/// the same; a terminal shown the line raw has nothing to act on. Outside its strings JSON is
/// ASCII, so every such character is inside a string, where the escape is valid. JSON that is
/// not UTF-8 (never what `serde_json` writes) is left as it is.
pub fn escape_json_controls(out: &mut Vec<u8>, start: usize) {
    let Some(json) = out
        .get(start..)
        .and_then(|tail| std::str::from_utf8(tail).ok())
    else {
        return;
    };
    if !json.chars().any(json_escaped) {
        return;
    }
    let mut escaped = String::with_capacity(json.len() + 16);
    for c in json.chars() {
        if json_escaped(c) {
            let _ = write!(escaped, "\\u{:04x}", u32::from(c));
        } else {
            escaped.push(c);
        }
    }
    out.truncate(start);
    out.extend_from_slice(escaped.as_bytes());
}

/// Stateful sanitizer state: escape strings may cross streaming frame boundaries.
#[derive(Clone, Copy, Debug, Default)]
enum State {
    #[default]
    Text,
    /// After ESC.
    Escape,
    /// After ESC and intermediate bytes (0x20–0x2F), until a final byte
    /// (0x30–0x7E): `ESC ( B`, which `tput sgr0` writes, is one of these.
    EscIntermediate,
    /// Inside CSI, until a final byte.
    Csi,
    /// Inside OSC/DCS/SOS/PM/APC, until BEL or ST, having dropped `len`
    /// characters of it.
    String { len: usize },
    /// ESC inside a string: `\` completes ST.
    StringEscape { len: usize },
}

/// The most of one escape string dropped before it is taken as unterminated:
/// a stray ESC must not hide the rest of a reply.
const STRING_LIMIT: usize = 4096;

/// The stripping cleaner for replies and tool output: it drops escape sequences (even split
/// across chunks, and unterminated ones, which end at the line), control characters and the
/// [`invisible`] formatting characters, except the zero-width joiners U+200C and U+200D, which
/// only shape what is shown (joined emoji, Indic and Persian scripts). U+2028 and U+2029 are
/// line breaks. Never for text a person consents to: that is [`visible`].
#[derive(Debug, Default)]
pub struct Sanitizer {
    state: State,
    /// Keep tabs, for text that leaves Octet (the clipboard, the vendor);
    /// the screen gets four spaces.
    tabs: bool,
}
impl Sanitizer {
    /// A sanitizer that keeps tabs.
    #[must_use]
    pub fn keeping_tabs() -> Self {
        Self {
            tabs: true,
            ..Self::default()
        }
    }
    /// `text` cleaned, continuing from what came before it.
    pub fn push(&mut self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for c in text.chars() {
            match self.state {
                State::Text => match c {
                    '\x1b' => self.state = State::Escape,
                    '\u{9b}' => self.state = State::Csi,
                    // C1 string introducers: DCS, SOS, OSC, PM, APC.
                    '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                        self.state = State::String { len: 0 };
                    }
                    '\n' | '\u{2028}' | '\u{2029}' => out.push('\n'),
                    '\t' if self.tabs => out.push(c),
                    '\t' => out.push_str("    "),
                    '\u{200c}' | '\u{200d}' => out.push(c),
                    c if !c.is_control() && !invisible(c) => out.push(c),
                    _ => {}
                },
                State::Escape => match c {
                    '[' => self.state = State::Csi,
                    ']' | 'P' | 'X' | '^' | '_' => self.state = State::String { len: 0 },
                    ' '..='/' => self.state = State::EscIntermediate,
                    _ => self.state = State::Text,
                },
                State::EscIntermediate => {
                    if !(' '..='/').contains(&c) {
                        self.state = State::Text;
                    }
                }
                State::Csi => {
                    if ('@'..='~').contains(&c) {
                        self.state = State::Text;
                    }
                }
                State::String { len } => match c {
                    '\x07' | '\u{9c}' => self.state = State::Text,
                    '\x1b' => self.state = State::StringEscape { len },
                    // Unterminated: the line it began on ends it.
                    '\n' | '\u{2028}' | '\u{2029}' => {
                        self.state = State::Text;
                        out.push('\n');
                    }
                    _ if len >= STRING_LIMIT => self.state = State::Text,
                    _ => self.state = State::String { len: len + 1 },
                },
                State::StringEscape { len } => match c {
                    '\\' | '\x07' => self.state = State::Text,
                    _ => self.state = State::String { len },
                },
            }
        }
        out
    }
}

/// `text` through a fresh [`Sanitizer`] that keeps tabs: a whole notice or error.
#[must_use]
pub fn strip(text: &str) -> String {
    Sanitizer::keeping_tabs().push(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_moves_to_before_the_token_or_count_it_falls_inside() {
        let text = "ab\\u{202e}cd[␠×9]e[␠×100 \\u{a0}×100]f";
        let token = text.find("\\u{").unwrap();
        for end in token + 1..token + "\\u{202e}".len() {
            assert_eq!(cut_at(text, end), token, "{end}");
        }
        assert_eq!(cut_at(text, token), token);
        assert_eq!(cut_at(text, token + 8), token + 8);
        for (count, form) in [("[␠×9]", "[␠×9]"), ("[␠×100", "[␠×100 \\u{a0}×100]")] {
            let open = text.find(count).unwrap();
            for end in (open + 1..open + form.len()).filter(|&end| text.is_char_boundary(end)) {
                assert_eq!(cut_at(text, end), open, "{form} {end}");
            }
            assert_eq!(cut_at(text, open + form.len()), open + form.len(), "{form}");
        }
        // Inside `␠` (three bytes): back to its start, then to before its count.
        assert_eq!(
            cut_at(text, text.find('␠').unwrap() + 1),
            text.find('[').unwrap()
        );
        // Brackets that are no count, and text past the end, are left alone.
        assert_eq!(cut_at("a[b c]d", 3), 3);
        assert_eq!(cut_at("a[x×9]d", 3), 3);
        assert_eq!(cut_at("ab", 9), 2);
        assert_eq!(cut_at("a\\u{zz}b", 4), 4);
    }

    #[test]
    fn visible_writes_every_hidden_character_as_fleets_token() {
        // Fleet's trust prompt wrote these before the rule was shared.
        assert_eq!(visible("/bin/cl\u{200b}aude"), "/bin/cl\\u{200b}aude");
        assert_eq!(visible("rm \u{202e}gpj.sh"), "rm \\u{202e}gpj.sh");
        assert_eq!(visible("/bin/a\n/bin/b"), "/bin/a\\u{a}/bin/b");
        assert_eq!(visible("naïve — ok"), "naïve — ok");
        // Each class: C0, ESC, DEL, C1, bidi, zero-width, tag, separators, the BOM.
        for (c, token) in [
            ('\u{0}', "\\u{0}"),
            ('\t', "\\u{9}"),
            ('\r', "\\u{d}"),
            ('\u{1b}', "\\u{1b}"),
            ('\u{7f}', "\\u{7f}"),
            ('\u{90}', "\\u{90}"),
            ('\u{9b}', "\\u{9b}"),
            ('\u{9d}', "\\u{9d}"),
            ('\u{9f}', "\\u{9f}"),
            ('\u{61c}', "\\u{61c}"),
            ('\u{200d}', "\\u{200d}"),
            ('\u{200f}', "\\u{200f}"),
            ('\u{2066}', "\\u{2066}"),
            ('\u{e0041}', "\\u{e0041}"),
            ('\u{2028}', "\\u{2028}"),
            ('\u{2029}', "\\u{2029}"),
            ('\u{feff}', "\\u{feff}"),
        ] {
            assert_eq!(visible(&format!("a{c}b")), format!("a{token}b"), "{c:?}");
        }
    }

    /// The characters consent text escapes, as the phone's rule lists them too: the control
    /// characters (Cc), the line and paragraph separators, and the Unicode
    /// `Default_Ignorable_Code_Point` ranges.
    const CONSENT_ESCAPED: &[(u32, u32)] = &[
        (0x0000, 0x001F),
        (0x007F, 0x009F),
        (0x2028, 0x2029),
        (0x00AD, 0x00AD),
        (0x034F, 0x034F),
        (0x061C, 0x061C),
        (0x115F, 0x1160),
        (0x17B4, 0x17B5),
        (0x180B, 0x180F),
        (0x200B, 0x200F),
        (0x202A, 0x202E),
        (0x2060, 0x206F),
        (0x3164, 0x3164),
        (0xFE00, 0xFE0F),
        (0xFEFF, 0xFEFF),
        (0xFFA0, 0xFFA0),
        (0xFFF0, 0xFFF8),
        (0x1BCA0, 0x1BCA3),
        (0x1D173, 0x1D17A),
        (0xE0000, 0xE0FFF),
        // The remaining format characters (Cf): some draw as nothing, the rest cost nothing escaped.
        (0x0600, 0x0605),
        (0x06DD, 0x06DD),
        (0x070F, 0x070F),
        (0x0890, 0x0891),
        (0x08E2, 0x08E2),
        (0xFFF9, 0xFFFB),
        (0x110BD, 0x110BD),
        (0x110CD, 0x110CD),
        (0x13430, 0x1343F),
    ];

    #[test]
    fn visible_escapes_exactly_the_listed_characters() {
        let listed = |c: u32| {
            CONSENT_ESCAPED
                .iter()
                .any(|&(lo, hi)| (lo..=hi).contains(&c))
        };
        for code in 0..=0x0010_FFFF_u32 {
            let Some(c) = char::from_u32(code) else {
                continue;
            };
            let shown = visible(&c.to_string());
            if listed(code) {
                assert_eq!(
                    shown,
                    format!("\\u{{{code:x}}}"),
                    "U+{code:04X} not escaped"
                );
            } else {
                assert_eq!(shown, c.to_string(), "U+{code:04X} escaped");
            }
        }
        // The draw-as-nothing cases the review found: a variation selector, a Hangul filler.
        assert_eq!(visible("/tmp/cl\u{fe0f}aude"), "/tmp/cl\\u{fe0f}aude");
        assert_eq!(visible("a\u{3164}b\u{115f}c"), "a\\u{3164}b\\u{115f}c");
        // An interlinear annotation mark, a format character that draws as nothing.
        assert_eq!(visible("/tmp/cl\u{fff9}aude"), "/tmp/cl\\u{fff9}aude");
    }

    #[test]
    fn visible_lines_keeps_only_line_breaks() {
        assert_eq!(
            visible_lines("ls \u{9d}x\u{9c}\nrm\r\n\u{2028}"),
            "ls \\u{9d}x\\u{9c}\nrm\\u{d}\n\\u{2028}"
        );
        // Nothing is dropped: every character of the input is in the output.
        let all: String = (0..0x3000u32).filter_map(char::from_u32).collect();
        let shown = visible_lines(&all);
        assert!(!shown.chars().any(|c| c != '\n' && hidden(c)));
        assert_eq!(
            shown.matches("\\u{").count(),
            all.chars().filter(|&c| c != '\n' && hidden(c)).count()
        );
    }

    #[test]
    fn strip_drops_escapes_and_invisible_characters_and_keeps_tabs() {
        assert_eq!(
            strip("a\tb\x1b[31mc\x1b]52;c;cm0=\x07d\u{200b}e\u{2028}f"),
            "a\tbcde\nf"
        );
    }
}
