//! Text normalisation shared by recognised lines and transcript Blocks.

/// Lower-cases, folds typographic variants that text recognition cannot tell
/// apart, and drops whitespace that does not separate two words.
pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        // Soft hyphens and zero-width characters are invisible on screen.
        if matches!(
            c,
            '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{fe0f}' | '\u{feff}'
        ) {
            continue;
        }
        if c.is_whitespace() {
            space = true;
            continue;
        }
        let folded = match c {
            '‘' | '’' | '‚' | '′' | '`' => '\'',
            '“' | '”' | '„' | '«' | '»' | '″' => '"',
            '‐' | '‑' | '‒' | '–' | '—' | '−' => '-',
            '…' => {
                out.push_str("..");
                '.'
            }
            c => c,
        };
        if space && folded.is_alphanumeric() && out.ends_with(char::is_alphanumeric) {
            out.push(' ');
        }
        space = false;
        out.extend(folded.to_lowercase());
    }
    out
}

/// The line without what a terminal or editor draws around the agent's text:
/// bullets, box borders, quote bars, and line numbers with diff signs.
pub fn without_gutter(line: &str) -> &str {
    let is_decoration = |c: char| {
        c.is_whitespace()
            || matches!(c, '\u{2500}'..='\u{259f}' | '\u{25a0}'..='\u{25ff}' | '\u{23fa}' | '\u{23bf}')
            || matches!(
                c,
                '•' | '·' | '*' | '|' | '>' | '›' | '❯' | '-' | '+' | '✓' | '✔' | '✗'
            )
    };
    let line = line.trim_matches(is_decoration);
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    // "12 + let x" or "12 let x", but not "12.5 mm" or "2nd".
    if digits > 0 && line[digits..].starts_with(char::is_whitespace) {
        line[digits..].trim_start_matches(is_decoration)
    } else {
        line
    }
}

/// Shortens `text` to at most `limit` characters, cutting at a space and marking
/// the cut with an ellipsis.
pub fn clip(text: &str, limit: usize) -> String {
    let Some((end, _)) = text.char_indices().nth(limit) else {
        return text.to_owned();
    };
    // Leave one character for the ellipsis.
    let cut = &text[..end];
    let cut = &cut[..cut.char_indices().next_back().map_or(0, |(at, _)| at)];
    let word = cut
        .rfind(char::is_whitespace)
        .filter(|&at| at > cut.len() / 2);
    format!("{}…", cut[..word.unwrap_or(cut.len())].trim_end())
}
