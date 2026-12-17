use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Debug, Default)]
pub struct GithubSlugger {
    occurrences: HashMap<String, usize>,
}

impl GithubSlugger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn slug(&mut self, value: &str) -> String {
        static STRIP_RE: OnceLock<Regex> = OnceLock::new();
        let re = STRIP_RE
            .get_or_init(|| Regex::new(r"[^\p{L}\p{M}\p{N}\p{Pc} -]").expect("valid slug regex"));
        let lowered = value.to_lowercase();
        let cleaned = re.replace_all(&lowered, "");
        let base = cleaned.replace(' ', "-");
        let mut candidate = base.clone();
        while self.occurrences.contains_key(&candidate) {
            let count = self.occurrences.entry(base.clone()).or_insert(0);
            *count += 1;
            candidate = format!("{base}-{count}");
        }
        self.occurrences.insert(candidate.clone(), 0);
        candidate
    }
}

struct BlockState {
    headings: Vec<String>,
    hrefs: Vec<String>,
}

pub fn extract_links(text: &str) -> Vec<String> {
    parse_markdown(text).hrefs
}

pub fn extract_relative_hrefs(text: &str) -> Vec<String> {
    static SCHEME_RE: OnceLock<Regex> = OnceLock::new();
    let scheme = SCHEME_RE.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());
    parse_markdown(text)
        .hrefs
        .into_iter()
        .filter(|h| {
            !h.is_empty() && !scheme.is_match(h) && !h.starts_with("//") && !h.starts_with('#')
        })
        .collect()
}

pub fn heading_slugs(text: &str) -> HashSet<String> {
    let mut slugger = GithubSlugger::new();
    let mut out = HashSet::new();
    for h in parse_markdown(text).headings {
        out.insert(slugger.slug(&h));
    }
    out
}

pub fn heading_texts(text: &str) -> Vec<String> {
    parse_markdown(text)
        .headings
        .into_iter()
        .map(|h| h.trim().to_lowercase())
        .collect()
}

fn parse_markdown(text: &str) -> BlockState {
    let raw_lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut state = BlockState {
        headings: Vec::new(),
        hrefs: Vec::new(),
    };

    // First collect link reference definitions roughly? Notice survey showed 0 refLinks in all 483 repo docs,
    // and bats tests use inline links `[text](href)`. Still skip fenced/indented code blocks properly!
    let mut i = 0usize;
    let mut fence: Option<(char, usize)> = None;
    let mut para_lines: Vec<&str> = Vec::new();
    let mut prev_blank = true;

    let flush_para = |para: &mut Vec<&str>, state: &mut BlockState| {
        if para.is_empty() {
            return;
        }
        let joined = para.join("\n");
        let parsed = parse_inline(&joined);
        state.hrefs.extend(parsed.hrefs);
        para.clear();
    };

    while i < raw_lines.len() {
        let line = raw_lines[i];
        if let Some((f_char, f_len)) = fence {
            if let Some((c, len, rest)) = parse_fence_open(line)
                && c == f_char
                && len >= f_len
                && rest.trim().is_empty()
            {
                fence = None;
            }
            i += 1;
            continue;
        }

        if let Some((c, len, info)) = parse_fence_open(line)
            && !(c == '`' && info.contains('`'))
        {
            flush_para(&mut para_lines, &mut state);
            fence = Some((c, len));
            prev_blank = false;
            i += 1;
            continue;
        }

        if line.trim().is_empty() {
            flush_para(&mut para_lines, &mut state);
            prev_blank = true;
            i += 1;
            continue;
        }

        // Indented code block (4 spaces or tab at start of block, after blank line or start)
        if para_lines.is_empty()
            && (line.starts_with("    ") || line.starts_with('\t'))
            && prev_blank
        {
            i += 1;
            continue;
        }

        // Setext heading underline for non-empty paragraph (before checking ATX/thematic break)
        if !para_lines.is_empty()
            && is_setext_underline(line)
            && !starts_like_list_or_quote(&para_lines)
        {
            let content = para_lines.join("\n");
            let parsed = parse_inline(content.trim());
            state.hrefs.extend(parsed.hrefs);
            state.headings.push(parsed.rendered);
            para_lines.clear();
            prev_blank = false;
            i += 1;
            continue;
        }

        // ATX heading
        if let Some(heading_inner) = parse_atx_heading(line) {
            flush_para(&mut para_lines, &mut state);
            let parsed = parse_inline(heading_inner);
            state.hrefs.extend(parsed.hrefs);
            state.headings.push(parsed.rendered);
            prev_blank = false;
            i += 1;
            continue;
        }

        // Thematic break (3+ of -, *, _ outside paragraph)
        if is_thematic_break(line) {
            flush_para(&mut para_lines, &mut state);
            prev_blank = false;
            i += 1;
            continue;
        }

        // List / blockquote / table line: append to para_lines for inline link scanning
        // (CommonMark flushes blocks; joining lines allows multi-line links & handles inline spans cleanly.)
        para_lines.push(line);
        prev_blank = false;
        i += 1;
    }

    flush_para(&mut para_lines, &mut state);
    state
}

fn starts_like_list_or_quote(lines: &[&str]) -> bool {
    lines.first().is_some_and(|l| {
        let t = l.trim_start();
        t.starts_with('>') || t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ")
    })
}

fn is_setext_underline(line: &str) -> bool {
    let trimmed_start = line.trim_start();
    let indent = line.len() - trimmed_start.len();
    if indent > 3 {
        return false;
    }
    let s = trimmed_start.trim_end();
    if s.is_empty() {
        return false;
    }
    let first = s.as_bytes()[0];
    if first != b'=' && first != b'-' {
        return false;
    }
    s.bytes().all(|b| b == first)
}

fn is_thematic_break(line: &str) -> bool {
    let s = line.trim();
    if s.len() < 3 {
        return false;
    }
    let leading = line.bytes().take_while(|b| *b == b' ').count();
    if leading > 3 {
        return false;
    }
    let mut marker: Option<u8> = None;
    let mut count = 0usize;
    for b in s.bytes() {
        if b == b' ' || b == b'\t' {
            continue;
        }
        match marker {
            None if matches!(b, b'-' | b'*' | b'_') => {
                marker = Some(b);
                count = 1;
            }
            Some(m) if b == m => count += 1,
            _ => return false,
        }
    }
    count >= 3
}

fn parse_fence_open(line: &str) -> Option<(char, usize, &str)> {
    let leading = line.bytes().take_while(|b| *b == b' ').count();
    if leading > 3 {
        return None;
    }
    let rest = &line[leading..];
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = rest.bytes().take_while(|b| *b == (first as u8)).count();
    if count < 3 {
        return None;
    }
    Some((first, count, &rest[count..]))
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let leading = line.bytes().take_while(|b| *b == b' ').count();
    if leading > 3 {
        return None;
    }
    let rest = &line[leading..];
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after = &rest[hashes..];
    if after.is_empty() {
        return Some("");
    }
    if !after.starts_with(' ') && !after.starts_with('\t') {
        return None;
    }
    let mut content = after.trim();
    // Strip optional closing sequence of # preceded by whitespace (or empty line of #)
    if let Some(without_hashes) = content.strip_suffix('#') {
        let stripped = without_hashes.trim_end_matches('#');
        if stripped.is_empty() {
            content = "";
        } else if stripped.ends_with(' ') || stripped.ends_with('\t') {
            content = stripped.trim_end();
        }
    }
    Some(content)
}

struct InlineResult {
    rendered: String,
    hrefs: Vec<String>,
}

fn is_ascii_punct(b: u8) -> bool {
    b.is_ascii_punctuation()
}

fn parse_inline(input: &str) -> InlineResult {
    let bytes = input.as_bytes();
    let mut rendered = String::with_capacity(input.len());
    let mut hrefs = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        // Backslash escape
        if bytes[i] == b'\\' && i + 1 < bytes.len() && is_ascii_punct(bytes[i + 1]) {
            rendered.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }

        // Inline code span
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|b| **b == b'`').count();
            if let Some(end_offset) = find_closing_backticks(&bytes[i + ticks..], ticks) {
                let raw_code = &input[i + ticks..i + ticks + end_offset];
                rendered.push_str(&normalize_code_span(raw_code));
                i = i + ticks + end_offset + ticks;
                continue;
            } else {
                for _ in 0..ticks {
                    rendered.push('`');
                }
                i += ticks;
                continue;
            }
        }

        // Image `![alt](dest)` -> do not collect link, render alt text
        if bytes[i] == b'!'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'['
            && let Some((label_end, _href, next_pos)) = try_parse_inline_link(input, i + 1)
        {
            let alt = &input[i + 2..label_end];
            let inner = parse_inline(alt);
            rendered.push_str(&inner.rendered);
            i = next_pos;
            continue;
        }

        // Link `[text](dest)`
        if bytes[i] == b'['
            && let Some((label_end, href, next_pos)) = try_parse_inline_link(input, i)
        {
            let label = &input[i + 1..label_end];
            let inner = parse_inline(label);
            rendered.push_str(&inner.rendered);
            hrefs.push(href);
            hrefs.extend(inner.hrefs);
            i = next_pos;
            continue;
        }

        // Softbreak / hardbreak inside inline
        if bytes[i] == b'\n' {
            rendered.push(' ');
            i += 1;
            continue;
        }

        // Emphasis delimiters (* or _ when flanking, matching CommonMark for heading text rendering)
        if bytes[i] == b'*' {
            let run = bytes[i..].iter().take_while(|b| **b == b'*').count();
            if let Some(close_rel) = find_closing_emph(&bytes[i + run..], b'*', run) {
                let inner = &input[i + run..i + run + close_rel];
                let parsed = parse_inline(inner);
                rendered.push_str(&parsed.rendered);
                hrefs.extend(parsed.hrefs);
                i = i + run + close_rel + run;
                continue;
            }
            for _ in 0..run {
                rendered.push('*');
            }
            i += run;
            continue;
        }

        if bytes[i] == b'_' {
            let prev_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric());
            let run = bytes[i..].iter().take_while(|b| **b == b'_').count();
            if !prev_word && let Some(close_rel) = find_closing_emph(&bytes[i + run..], b'_', run) {
                let after = i + run + close_rel + run;
                let next_word = after < bytes.len() && bytes[after].is_ascii_alphanumeric();
                if !next_word {
                    let inner = &input[i + run..i + run + close_rel];
                    let parsed = parse_inline(inner);
                    rendered.push_str(&parsed.rendered);
                    hrefs.extend(parsed.hrefs);
                    i = after;
                    continue;
                }
            }
            for _ in 0..run {
                rendered.push('_');
            }
            i += run;
            continue;
        }

        // UTF-8 char step
        let ch = input[i..].chars().next().unwrap();
        rendered.push(ch);
        i += ch.len_utf8();
    }

    InlineResult { rendered, hrefs }
}

fn find_closing_backticks(hay: &[u8], ticks: usize) -> Option<usize> {
    let mut i = 0usize;
    while i < hay.len() {
        if hay[i] == b'`' {
            let run = hay[i..].iter().take_while(|b| **b == b'`').count();
            if run == ticks {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn normalize_code_span(raw: &str) -> String {
    let replaced = raw.replace('\n', " ");
    if replaced.len() >= 2
        && replaced.starts_with(' ')
        && replaced.ends_with(' ')
        && !replaced.bytes().all(|b| b == b' ')
    {
        replaced[1..replaced.len() - 1].to_string()
    } else {
        replaced
    }
}

fn find_closing_emph(hay: &[u8], delim: u8, run: usize) -> Option<usize> {
    if hay.is_empty() || hay[0].is_ascii_whitespace() {
        return None;
    }
    let mut i = 0usize;
    while i < hay.len() {
        if hay[i] == b'\\' && i + 1 < hay.len() {
            i += 2;
            continue;
        }
        if hay[i] == b'`' {
            let ticks = hay[i..].iter().take_while(|b| **b == b'`').count();
            if let Some(end) = find_closing_backticks(&hay[i + ticks..], ticks) {
                i = i + ticks + end + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if hay[i] == delim {
            let c_run = hay[i..].iter().take_while(|b| **b == delim).count();
            if c_run == run && i > 0 && !hay[i - 1].is_ascii_whitespace() {
                return Some(i);
            }
            i += c_run;
            continue;
        }
        i += 1;
    }
    None
}

/// Try to parse `[label](dest "optional title")` starting at `bytes[start] == b'['`.
/// Returns `(label_end_idx, href, next_pos_after_closing_paren)`.
fn try_parse_inline_link(input: &str, start: usize) -> Option<(usize, String, usize)> {
    let bytes = input.as_bytes();
    let mut i = start + 1;
    let mut bracket_depth = 1i32;

    while i < bytes.len() && bracket_depth > 0 {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|b| **b == b'`').count();
            if let Some(end) = find_closing_backticks(&bytes[i + ticks..], ticks) {
                i = i + ticks + end + ticks;
                continue;
            }
            i += ticks;
            continue;
        }
        if bytes[i] == b'[' {
            bracket_depth += 1;
        } else if bytes[i] == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                break;
            }
        }
        i += 1;
    }
    if bracket_depth != 0 {
        return None;
    }
    let label_end = i;
    i += 1;
    if i >= bytes.len() || bytes[i] != b'(' {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }

    let raw_href = if bytes[i] == b'<' {
        i += 1;
        let dest_start = i;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'>' {
                break;
            }
            if bytes[i] == b'\n' || bytes[i] == b'<' {
                return None;
            }
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'>' {
            return None;
        }
        let href = unescape_link_dest(&input[dest_start..i]);
        i += 1;
        href
    } else if bytes[i] == b')' {
        String::new()
    } else {
        let dest_start = i;
        let mut paren_depth = 0i32;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() && is_ascii_punct(bytes[i + 1]) {
                i += 2;
                continue;
            }
            if bytes[i].is_ascii_control() || bytes[i].is_ascii_whitespace() {
                break;
            }
            if bytes[i] == b'(' {
                paren_depth += 1;
            } else if bytes[i] == b')' {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
            }
            i += 1;
        }
        if paren_depth != 0 {
            return None;
        }
        unescape_link_dest(&input[dest_start..i])
    };

    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    // Optional link title
    if i < bytes.len() && matches!(bytes[i], b'"' | b'\'' | b'(') {
        let close = if bytes[i] == b'(' { b')' } else { bytes[i] };
        i += 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == close {
                i += 1;
                break;
            }
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    if i >= bytes.len() || bytes[i] != b')' {
        return None;
    }
    Some((label_end, raw_href, i + 1))
}

fn unescape_link_dest(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && is_ascii_punct(bytes[i + 1]) {
            out.push(bytes[i + 1] as char);
            i += 2;
        } else {
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_links_ignores_code_and_preserves_percent_escapes() {
        let doc = "# [Foo](target.md) and *Bar* `Baz`\n# Repeat\n# Repeat\n\n[ok](caf%C3%A9%20file.md#%C3%BCber-caf%C3%A9)\n[bad](other%ZZ.md#x)\n[multi\nline](m.md)\n```\n[pseudo](fake.md)\n```\n`[inline-code](fake2.md)`\n";
        let links = extract_links(doc);
        assert_eq!(
            links,
            vec![
                "target.md",
                "caf%C3%A9%20file.md#%C3%BCber-caf%C3%A9",
                "other%ZZ.md#x",
                "m.md"
            ]
        );
        let slugs = heading_slugs(doc);
        assert!(slugs.contains("foo-and-bar-baz"));
        assert!(slugs.contains("repeat"));
        assert!(slugs.contains("repeat-1"));
    }

    #[test]
    fn unicode_slug_matches_github_slugger() {
        let mut s = GithubSlugger::new();
        assert_eq!(s.slug("Über Café"), "über-café");
    }
}
