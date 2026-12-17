use serde_json::{Map, Number, Value};
use std::collections::HashSet;

#[derive(Debug, Clone)]
struct Line<'a> {
    indent: usize,
    raw: &'a str,
    trimmed: &'a str,
}

/// Parse YAML frontmatter mapping into `serde_json::Value::Object`, enforcing `uniqueKeys`.
pub fn parse_yaml_mapping(yaml_body: &str) -> Result<Value, String> {
    let mut lines: Vec<Line<'_>> = Vec::new();
    for raw in yaml_body.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if raw.contains('\t') && raw.trim_start_matches(' ').starts_with('\t') {
            return Err("tabs cannot be used for indentation in YAML".to_string());
        }
        let indent = raw.bytes().take_while(|b| *b == b' ').count();
        let rest = &raw[indent..];
        let trimmed = strip_comment_and_trim(rest);
        if trimmed.is_empty() {
            continue;
        }
        lines.push(Line {
            indent,
            raw,
            trimmed,
        });
    }

    if lines.is_empty() {
        return Err("frontmatter must be a mapping".to_string());
    }
    if lines[0].trimmed.starts_with("- ") || lines[0].trimmed == "-" {
        return Err("frontmatter must be a mapping".to_string());
    }

    let base_indent = lines[0].indent;
    let mut idx = 0usize;
    let map = parse_block_mapping(&lines, &mut idx, base_indent)?;
    if idx != lines.len() {
        return Err(format!("unexpected YAML line: {}", lines[idx].trimmed));
    }
    Ok(Value::Object(map))
}

fn strip_comment_and_trim(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for i in 0..bytes.len() {
        let b = bytes[i];
        if in_double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                return s[..i].trim_end();
            }
            _ => {}
        }
    }
    s.trim_end()
}

fn parse_block_mapping(
    lines: &[Line<'_>],
    idx: &mut usize,
    indent: usize,
) -> Result<Map<String, Value>, String> {
    let mut map = Map::new();
    let mut seen = HashSet::new();

    while *idx < lines.len() {
        let line = &lines[*idx];
        if line.indent < indent {
            break;
        }
        if line.indent > indent {
            return Err(format!("unexpected indentation at: {}", line.trimmed));
        }
        if line.trimmed.starts_with("- ") || line.trimmed == "-" {
            break;
        }

        let (key, val_part) = split_key_value(line.trimmed)?;
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate YAML key '{key}'"));
        }
        *idx += 1;

        let val = if !val_part.is_empty() {
            if val_part == "|" || val_part == ">" || val_part == "|-" || val_part == ">-" {
                parse_block_scalar(lines, idx, indent, val_part.starts_with('>'))?
            } else {
                parse_inline_or_flow(val_part, lines, idx)?
            }
        } else if *idx < lines.len() && lines[*idx].indent > indent {
            let child_indent = lines[*idx].indent;
            if lines[*idx].trimmed.starts_with("- ") || lines[*idx].trimmed == "-" {
                Value::Array(parse_block_sequence(lines, idx, child_indent)?)
            } else {
                Value::Object(parse_block_mapping(lines, idx, child_indent)?)
            }
        } else if *idx < lines.len()
            && lines[*idx].indent == indent
            && (lines[*idx].trimmed.starts_with("- ") || lines[*idx].trimmed == "-")
        {
            Value::Array(parse_block_sequence(lines, idx, indent)?)
        } else {
            Value::Null
        };

        map.insert(key, val);
    }
    Ok(map)
}

fn parse_block_sequence(
    lines: &[Line<'_>],
    idx: &mut usize,
    indent: usize,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    while *idx < lines.len() {
        let line = &lines[*idx];
        if line.indent < indent {
            break;
        }
        if line.indent > indent {
            return Err(format!("unexpected sequence indentation: {}", line.trimmed));
        }
        let rest = if line.trimmed == "-" {
            ""
        } else if let Some(r) = line.trimmed.strip_prefix("- ") {
            r.trim()
        } else {
            break;
        };
        *idx += 1;
        if rest.is_empty() {
            if *idx < lines.len() && lines[*idx].indent > indent {
                let next_indent = lines[*idx].indent;
                if lines[*idx].trimmed.starts_with("- ") || lines[*idx].trimmed == "-" {
                    out.push(Value::Array(parse_block_sequence(lines, idx, next_indent)?));
                } else {
                    out.push(Value::Object(parse_block_mapping(lines, idx, next_indent)?));
                }
            } else {
                out.push(Value::Null);
            }
        } else {
            out.push(parse_inline_or_flow(rest, lines, idx)?);
        }
    }
    Ok(out)
}

fn parse_block_scalar(
    lines: &[Line<'_>],
    idx: &mut usize,
    parent_indent: usize,
    folded: bool,
) -> Result<Value, String> {
    let mut parts = Vec::new();
    let mut scalar_indent: Option<usize> = None;
    while *idx < lines.len() {
        let line = &lines[*idx];
        if line.indent <= parent_indent {
            break;
        }
        let base = *scalar_indent.get_or_insert(line.indent);
        let text = if line.raw.len() > base {
            &line.raw[base..]
        } else {
            line.trimmed
        };
        parts.push(text);
        *idx += 1;
    }
    let joined = if folded {
        parts.join(" ")
    } else {
        parts.join("\n")
    };
    Ok(Value::String(joined))
}

fn split_key_value(line: &str) -> Result<(String, &str), String> {
    let bytes = line.as_bytes();
    if bytes.first() == Some(&b'"') || bytes.first() == Some(&b'\'') {
        let q = bytes[0];
        let mut i = 1usize;
        let mut escaped = false;
        while i < bytes.len() {
            if q == b'"' {
                if escaped {
                    escaped = false;
                } else if bytes[i] == b'\\' {
                    escaped = true;
                } else if bytes[i] == b'"' {
                    break;
                }
            } else if bytes[i] == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                break;
            }
            i += 1;
        }
        if i >= bytes.len() {
            return Err("unterminated quoted YAML key".to_string());
        }
        let key_val = parse_quoted_scalar(&line[..=i])?;
        let key = key_val
            .as_str()
            .ok_or_else(|| "YAML key must be string".to_string())?
            .to_string();
        let after = line[i + 1..].trim_start();
        let rest = after
            .strip_prefix(':')
            .ok_or_else(|| format!("expected ':' after key '{key}'"))?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return Err(format!("expected whitespace after ':' for key '{key}'"));
        }
        return Ok((key, rest.trim()));
    }

    for (pos, ch) in line.char_indices() {
        if ch == ':' {
            let after = &line[pos + 1..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                let key = line[..pos].trim();
                if key.is_empty() {
                    return Err("empty YAML key".to_string());
                }
                if key.starts_with('[') || key.starts_with('{') {
                    return Err("complex YAML key not supported".to_string());
                }
                return Ok((key.to_string(), after.trim()));
            }
        }
    }
    Err(format!("invalid YAML mapping entry: {line}"))
}

fn parse_inline_or_flow(
    val_part: &str,
    lines: &[Line<'_>],
    idx: &mut usize,
) -> Result<Value, String> {
    let trimmed = val_part.trim();
    if trimmed.starts_with('[') {
        let mut buf = trimmed.to_string();
        while !flow_balanced(&buf, '[', ']')? {
            if *idx >= lines.len() {
                return Err("unterminated flow sequence '['".to_string());
            }
            buf.push(' ');
            buf.push_str(lines[*idx].trimmed);
            *idx += 1;
        }
        return parse_flow_value(&buf);
    }
    if trimmed.starts_with('{') {
        let mut buf = trimmed.to_string();
        while !flow_balanced(&buf, '{', '}')? {
            if *idx >= lines.len() {
                return Err("unterminated flow mapping '{'".to_string());
            }
            buf.push(' ');
            buf.push_str(lines[*idx].trimmed);
            *idx += 1;
        }
        return parse_flow_value(&buf);
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        return parse_quoted_scalar(trimmed);
    }
    Ok(parse_plain_scalar(trimmed))
}

fn flow_balanced(s: &str, open: char, close: char) -> Result<bool, String> {
    let mut depth = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_double {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                } else {
                    in_single = false;
                }
            }
            continue;
        }
        if c == '"' {
            in_double = true;
        } else if c == '\'' {
            in_single = true;
        } else if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth < 0 {
                return Err("unexpected closing delimiter in YAML flow collection".to_string());
            }
        }
    }
    Ok(depth == 0 && !in_single && !in_double)
}

fn parse_flow_value(s: &str) -> Result<Value, String> {
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    let v = parse_flow_elem(s, bytes, &mut pos)?;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos != bytes.len() {
        return Err(format!(
            "trailing YAML tokens after flow value: {}",
            &s[pos..]
        ));
    }
    Ok(v)
}

fn parse_flow_elem(s: &str, bytes: &[u8], pos: &mut usize) -> Result<Value, String> {
    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
    if *pos >= bytes.len() {
        return Err("unexpected end of YAML flow value".to_string());
    }
    match bytes[*pos] {
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos < bytes.len() && bytes[*pos] == b']' {
                *pos += 1;
                return Ok(Value::Array(items));
            }
            loop {
                items.push(parse_flow_elem(s, bytes, pos)?);
                while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                    *pos += 1;
                }
                if *pos >= bytes.len() {
                    return Err("unterminated flow sequence '['".to_string());
                }
                if bytes[*pos] == b']' {
                    *pos += 1;
                    return Ok(Value::Array(items));
                }
                if bytes[*pos] == b',' {
                    *pos += 1;
                    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                        *pos += 1;
                    }
                    if *pos < bytes.len() && bytes[*pos] == b']' {
                        *pos += 1;
                        return Ok(Value::Array(items));
                    }
                } else {
                    return Err("expected ',' or ']' in flow sequence".to_string());
                }
            }
        }
        b'{' => {
            *pos += 1;
            let mut map = Map::new();
            let mut seen = HashSet::new();
            while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos < bytes.len() && bytes[*pos] == b'}' {
                *pos += 1;
                return Ok(Value::Object(map));
            }
            loop {
                let k_val = parse_flow_elem(s, bytes, pos)?;
                let k = match k_val {
                    Value::String(st) => st,
                    other => other.to_string(),
                };
                if !seen.insert(k.clone()) {
                    return Err(format!("duplicate YAML key '{k}'"));
                }
                while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                    *pos += 1;
                }
                if *pos >= bytes.len() || bytes[*pos] != b':' {
                    return Err("expected ':' in flow mapping".to_string());
                }
                *pos += 1;
                let v = parse_flow_elem(s, bytes, pos)?;
                map.insert(k, v);
                while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                    *pos += 1;
                }
                if *pos >= bytes.len() {
                    return Err("unterminated flow mapping '{'".to_string());
                }
                if bytes[*pos] == b'}' {
                    *pos += 1;
                    return Ok(Value::Object(map));
                }
                if bytes[*pos] == b',' {
                    *pos += 1;
                    while *pos < bytes.len() && bytes[*pos].is_ascii_whitespace() {
                        *pos += 1;
                    }
                    if *pos < bytes.len() && bytes[*pos] == b'}' {
                        *pos += 1;
                        return Ok(Value::Object(map));
                    }
                } else {
                    return Err("expected ',' or '}' in flow mapping".to_string());
                }
            }
        }
        b'"' => {
            let start = *pos;
            *pos += 1;
            let mut escaped = false;
            while *pos < bytes.len() {
                if escaped {
                    escaped = false;
                } else if bytes[*pos] == b'\\' {
                    escaped = true;
                } else if bytes[*pos] == b'"' {
                    *pos += 1;
                    return parse_quoted_scalar(&s[start..*pos]);
                }
                *pos += 1;
            }
            Err("unterminated double-quoted string".to_string())
        }
        b'\'' => {
            let start = *pos;
            *pos += 1;
            while *pos < bytes.len() {
                if bytes[*pos] == b'\'' {
                    if *pos + 1 < bytes.len() && bytes[*pos + 1] == b'\'' {
                        *pos += 2;
                        continue;
                    }
                    *pos += 1;
                    return parse_quoted_scalar(&s[start..*pos]);
                }
                *pos += 1;
            }
            Err("unterminated single-quoted string".to_string())
        }
        _ => {
            let start = *pos;
            while *pos < bytes.len()
                && !matches!(bytes[*pos], b',' | b']' | b'}' | b':' | b'[' | b'{')
            {
                *pos += 1;
            }
            let raw = s[start..*pos].trim();
            if raw.is_empty() {
                return Err("empty scalar in flow collection".to_string());
            }
            Ok(parse_plain_scalar(raw))
        }
    }
}

fn parse_quoted_scalar(s: &str) -> Result<Value, String> {
    if s.starts_with('"') {
        if !s.ends_with('"') || s.len() < 2 {
            return Err("unterminated double-quoted YAML string".to_string());
        }
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('/') => out.push('/'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => return Err("dangling escape in quoted YAML string".to_string()),
                }
            } else {
                out.push(c);
            }
        }
        return Ok(Value::String(out));
    }
    if s.starts_with('\'') {
        if !s.ends_with('\'') || s.len() < 2 {
            return Err("unterminated single-quoted YAML string".to_string());
        }
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    return Err("unescaped single quote inside single-quoted string".to_string());
                }
            } else {
                out.push(c);
            }
        }
        return Ok(Value::String(out));
    }
    Err("expected quoted scalar".to_string())
}

fn parse_plain_scalar(s: &str) -> Value {
    match s {
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        "null" | "Null" | "NULL" | "~" => Value::Null,
        _ => {
            if let Ok(i) = s.parse::<i64>()
                && !s.starts_with('+')
                && !(s.len() > 1 && s.starts_with('0') && !s.starts_with("0."))
            {
                return Value::Number(Number::from(i));
            }
            if let Ok(f) = s.parse::<f64>()
                && f.is_finite()
                && s.contains('.')
                && let Some(n) = Number::from_f64(f)
            {
                return Value::Number(n);
            }
            Value::String(s.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_command_and_agent_frontmatter_patterns() {
        let cmd_yaml =
            "description: Run the loom dev loop\nargument-hint: [slice]\nmodel: sonnet\nempty:";
        let v = parse_yaml_mapping(cmd_yaml).expect("valid yaml");
        assert_eq!(
            v,
            json!({
                "description": "Run the loom dev loop",
                "argument-hint": ["slice"],
                "model": "sonnet",
                "empty": null
            })
        );

        let quoted = "description: \"[--json]\"\nflag: true";
        let qv = parse_yaml_mapping(quoted).expect("valid quoted");
        assert_eq!(qv["description"], "[--json]");
        assert_eq!(qv["flag"], true);
    }

    #[test]
    fn rejects_unterminated_and_duplicate_keys() {
        assert!(parse_yaml_mapping("description: [unterminated").is_err());
        assert!(parse_yaml_mapping("a: 1\na: 2").is_err());
        assert!(parse_yaml_mapping("- item").is_err());
    }
}
