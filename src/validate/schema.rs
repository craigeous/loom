use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct CompiledSchema {
    root: Value,
}

impl CompiledSchema {
    pub fn compile(root: &Value) -> Result<Self, String> {
        let obj = root
            .as_object()
            .ok_or_else(|| format!("expected object, got {}", json_type(root)))?;
        validate_schema_node(root, root)?;
        if let Some(id) = obj.get("$id")
            && !id.is_string()
        {
            return Err("$id must be a string".to_string());
        }
        Ok(Self { root: root.clone() })
    }

    pub fn validate(&self, instance: &Value) -> Vec<(String, String)> {
        let mut errors = Vec::new();
        validate_against(&self.root, &self.root, instance, "", &mut errors);
        errors
    }

    pub fn is_valid(&self, instance: &Value) -> bool {
        self.validate(instance).is_empty()
    }
}

pub fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub fn deep_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            if x == y {
                return true;
            }
            match (x.as_f64(), y.as_f64()) {
                (Some(fx), Some(fy)) => fx == fy,
                _ => false,
            }
        }
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| deep_equal(x, y))
        }
        (Value::Object(xm), Value::Object(ym)) => {
            xm.len() == ym.len()
                && xm
                    .iter()
                    .all(|(k, xv)| ym.get(k).is_some_and(|yv| deep_equal(xv, yv)))
        }
        _ => false,
    }
}

fn is_valid_type_keyword(t: &str) -> bool {
    matches!(
        t,
        "null" | "boolean" | "object" | "array" | "number" | "string" | "integer"
    )
}

fn is_nonneg_int(v: &Value) -> bool {
    if v.as_u64().is_some() {
        return true;
    }
    if let Some(f) = v.as_f64() {
        return f >= 0.0 && f.fract() == 0.0 && f <= (u64::MAX as f64);
    }
    false
}

fn as_usize_count(v: &Value) -> Option<usize> {
    if let Some(u) = v.as_u64() {
        return usize::try_from(u).ok();
    }
    if let Some(f) = v.as_f64()
        && f >= 0.0
        && f.fract() == 0.0
        && f <= (usize::MAX as f64)
    {
        return Some(f as usize);
    }
    None
}

fn validate_schema_node(root: &Value, node: &Value) -> Result<(), String> {
    if node.is_boolean() {
        return Ok(());
    }
    let Some(obj) = node.as_object() else {
        return Err(format!(
            "schema must be object or boolean, got {}",
            json_type(node)
        ));
    };

    if let Some(t) = obj.get("type") {
        match t {
            Value::String(s) => {
                if !is_valid_type_keyword(s) {
                    return Err(format!("invalid type: '{s}'"));
                }
            }
            Value::Array(arr) => {
                if arr.is_empty() {
                    return Err("type array must not be empty".to_string());
                }
                let mut seen = HashSet::new();
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "type array items must be strings".to_string())?;
                    if !is_valid_type_keyword(s) {
                        return Err(format!("invalid type: '{s}'"));
                    }
                    if !seen.insert(s) {
                        return Err(format!("duplicate type in type array: '{s}'"));
                    }
                }
            }
            _ => return Err("type must be string or array of strings".to_string()),
        }
    }

    if let Some(r) = obj.get("$ref") {
        let ptr = r
            .as_str()
            .ok_or_else(|| "$ref must be a string".to_string())?;
        if resolve_local_ref(root, ptr).is_none() {
            return Err(format!("can't resolve reference {ptr}"));
        }
    }

    if let Some(p) = obj.get("pattern") {
        let pat = p
            .as_str()
            .ok_or_else(|| "pattern must be a string".to_string())?;
        compile_schema_regex(pat)?;
    }

    if let Some(req) = obj.get("required") {
        let arr = req
            .as_array()
            .ok_or_else(|| "required must be array".to_string())?;
        for item in arr {
            if !item.is_string() {
                return Err("required items must be strings".to_string());
            }
        }
    }

    if let Some(en) = obj.get("enum") {
        let arr = en
            .as_array()
            .ok_or_else(|| "enum must be array".to_string())?;
        if arr.is_empty() {
            return Err("enum must not be empty".to_string());
        }
    }

    for k in [
        "minItems",
        "maxItems",
        "minLength",
        "maxLength",
        "minContains",
        "maxContains",
        "minProperties",
        "maxProperties",
    ] {
        if let Some(v) = obj.get(k)
            && !is_nonneg_int(v)
        {
            return Err(format!("{k} must be a non-negative integer"));
        }
    }

    for k in ["minimum", "maximum"] {
        if let Some(v) = obj.get(k)
            && !v.is_number()
        {
            return Err(format!("{k} must be a number"));
        }
    }

    if let Some(v) = obj.get("uniqueItems")
        && !v.is_boolean()
    {
        return Err("uniqueItems must be a boolean".to_string());
    }

    for map_kw in ["properties", "$defs", "definitions"] {
        if let Some(v) = obj.get(map_kw) {
            let map = v
                .as_object()
                .ok_or_else(|| format!("{map_kw} must be object"))?;
            for sub in map.values() {
                validate_schema_node(root, sub)?;
            }
        }
    }

    if let Some(v) = obj.get("patternProperties") {
        let map = v
            .as_object()
            .ok_or_else(|| "patternProperties must be object".to_string())?;
        for (pat, sub) in map {
            compile_schema_regex(pat)?;
            validate_schema_node(root, sub)?;
        }
    }

    if let Some(v) = obj.get("dependentRequired") {
        let map = v
            .as_object()
            .ok_or_else(|| "dependentRequired must be object".to_string())?;
        for req_list in map.values() {
            let arr = req_list
                .as_array()
                .ok_or_else(|| "dependentRequired values must be arrays".to_string())?;
            for item in arr {
                if !item.is_string() {
                    return Err("dependentRequired items must be strings".to_string());
                }
            }
        }
    }

    for sub_kw in [
        "items",
        "additionalProperties",
        "contains",
        "if",
        "then",
        "else",
        "not",
        "propertyNames",
    ] {
        if let Some(sub) = obj.get(sub_kw) {
            validate_schema_node(root, sub)?;
        }
    }

    for arr_kw in ["allOf", "anyOf", "oneOf", "prefixItems"] {
        if let Some(v) = obj.get(arr_kw) {
            let arr = v
                .as_array()
                .ok_or_else(|| format!("{arr_kw} must be array"))?;
            if arr_kw != "prefixItems" && arr.is_empty() {
                return Err(format!("{arr_kw} must not be empty"));
            }
            for sub in arr {
                validate_schema_node(root, sub)?;
            }
        }
    }

    Ok(())
}

fn resolve_local_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    if reference == "#" {
        return Some(root);
    }
    let rest = reference.strip_prefix("#/")?;
    let mut cur = root;
    for raw_seg in rest.split('/') {
        let seg = raw_seg.replace("~1", "/").replace("~0", "~");
        match cur {
            Value::Object(map) => cur = map.get(&seg)?,
            Value::Array(arr) => {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

#[derive(Debug)]
enum PatternMatcher {
    Relpath,
    LogsNoDotDot,
    Regex(Regex),
}

impl PatternMatcher {
    fn is_match(&self, s: &str) -> bool {
        match self {
            PatternMatcher::Relpath => {
                !s.is_empty()
                    && !s.starts_with('/')
                    && !s.contains("//")
                    && !s.split('/').any(|seg| seg == "." || seg == "..")
                    && !s
                        .chars()
                        .any(|c| (c as u32) <= 0x1f || c == '\x7f' || c == '\\')
            }
            PatternMatcher::LogsNoDotDot => {
                static LOGS_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
                let re = LOGS_RE.get_or_init(|| {
                    Regex::new(r"^logs/[a-z0-9][a-z0-9._/-]*$").expect("valid logs regex")
                });
                re.is_match(s) && !s.contains("..")
            }
            PatternMatcher::Regex(re) => re.is_match(s),
        }
    }
}

fn translate_js_regex(pat: &str) -> String {
    let chars: Vec<char> = pat.chars().collect();
    let mut out = String::with_capacity(pat.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            if chars[i + 1] == 'u'
                && i + 5 < chars.len()
                && chars[i + 2..i + 6].iter().all(|c| c.is_ascii_hexdigit())
            {
                out.push_str("\\u{");
                for ch in &chars[i + 2..i + 6] {
                    out.push(*ch);
                }
                out.push('}');
                i += 6;
                continue;
            }
            if chars[i + 1] == 'x'
                && i + 3 < chars.len()
                && chars[i + 2..i + 4].iter().all(|c| c.is_ascii_hexdigit())
            {
                out.push_str("\\u{00");
                out.push(chars[i + 2]);
                out.push(chars[i + 3]);
                out.push('}');
                i += 4;
                continue;
            }
            out.push('\\');
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn compile_schema_regex(pat: &str) -> Result<PatternMatcher, String> {
    if pat == r"^(?!/)(?!.*(^|/)\.\.?(/|$))(?!.*//)[^\u0000-\u001f\u007f\\]+$" {
        return Ok(PatternMatcher::Relpath);
    }
    if pat == r"^logs/(?!.*\.\.)[a-z0-9][a-z0-9._/-]*$" {
        return Ok(PatternMatcher::LogsNoDotDot);
    }
    let translated = translate_js_regex(pat);
    Regex::new(&translated)
        .map(PatternMatcher::Regex)
        .map_err(|e| format!("invalid regex '{pat}': {e}"))
}

fn matches_json_type(v: &Value, expected: &str) -> bool {
    match expected {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => {
            if v.as_i64().is_some() || v.as_u64().is_some() {
                true
            } else if let Some(f) = v.as_f64() {
                f.is_finite() && f.fract() == 0.0
            } else {
                false
            }
        }
        _ => false,
    }
}

fn is_valid_uri(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    let mut sch = scheme.bytes();
    let Some(first) = sch.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    if !sch.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return false;
    }
    if rest.is_empty() {
        return false;
    }
    // Reject whitespace, ASCII control chars, backslash, angle brackets, quotes, braces, caret, backtick, pipe.
    !rest.bytes().any(|b| {
        b <= 0x20
            || b == 0x7f
            || matches!(
                b,
                b'\\' | b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`'
            )
    })
}

fn join_ptr(base: &str, seg: &str) -> String {
    let escaped = seg.replace('~', "~0").replace('/', "~1");
    format!("{base}/{escaped}")
}

fn validate_against(
    root: &Value,
    schema: &Value,
    instance: &Value,
    path: &str,
    errors: &mut Vec<(String, String)>,
) {
    if let Some(b) = schema.as_bool() {
        if !b {
            errors.push((path.to_string(), "boolean schema is false".to_string()));
        }
        return;
    }
    let Some(obj) = schema.as_object() else {
        errors.push((path.to_string(), "invalid schema node".to_string()));
        return;
    };

    if let Some(ref_str) = obj.get("$ref").and_then(|v| v.as_str()) {
        if let Some(target) = resolve_local_ref(root, ref_str) {
            validate_against(root, target, instance, path, errors);
        } else {
            errors.push((path.to_string(), format!("unresolved $ref {ref_str}")));
        }
    }

    if let Some(t) = obj.get("type") {
        let mut type_ok = false;
        let type_label = match t {
            Value::String(s) => {
                type_ok = matches_json_type(instance, s);
                s.clone()
            }
            Value::Array(arr) => {
                let mut names = Vec::with_capacity(arr.len());
                for item in arr {
                    if let Some(s) = item.as_str() {
                        names.push(s);
                        if matches_json_type(instance, s) {
                            type_ok = true;
                        }
                    }
                }
                names.join(",")
            }
            _ => String::new(),
        };
        if !type_ok {
            errors.push((path.to_string(), format!("must be {type_label}")));
        }
    }

    if let Some(c) = obj.get("const")
        && !deep_equal(instance, c)
    {
        errors.push((path.to_string(), "must be equal to constant".to_string()));
    }

    if let Some(en) = obj.get("enum").and_then(|v| v.as_array())
        && !en.iter().any(|cand| deep_equal(instance, cand))
    {
        errors.push((
            path.to_string(),
            "must be equal to one of the allowed values".to_string(),
        ));
    }

    if let Some(s) = instance.as_str() {
        let char_len = s.chars().count();
        if let Some(min_l) = obj.get("minLength").and_then(as_usize_count)
            && char_len < min_l
        {
            errors.push((
                path.to_string(),
                format!("must NOT have fewer than {min_l} characters"),
            ));
        }
        if let Some(max_l) = obj.get("maxLength").and_then(as_usize_count)
            && char_len > max_l
        {
            errors.push((
                path.to_string(),
                format!("must NOT have more than {max_l} characters"),
            ));
        }
        if let Some(pat) = obj.get("pattern").and_then(|v| v.as_str()) {
            match compile_schema_regex(pat) {
                Ok(matcher) if !matcher.is_match(s) => {
                    errors.push((path.to_string(), format!("must match pattern \"{pat}\"")));
                }
                Err(_) => {
                    errors.push((path.to_string(), format!("must match pattern \"{pat}\"")));
                }
                _ => {}
            }
        }
        if let Some(fmt) = obj.get("format").and_then(|v| v.as_str())
            && fmt == "uri"
            && !is_valid_uri(s)
        {
            errors.push((path.to_string(), "must match format \"uri\"".to_string()));
        }
    }

    if let Some(num) = instance.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(|v| v.as_f64())
            && num < min
        {
            errors.push((path.to_string(), format!("must be >= {min}")));
        }
        if let Some(max) = obj.get("maximum").and_then(|v| v.as_f64())
            && num > max
        {
            errors.push((path.to_string(), format!("must be <= {max}")));
        }
    }

    if let Some(map) = instance.as_object() {
        if let Some(req) = obj.get("required").and_then(|v| v.as_array()) {
            for r in req {
                if let Some(prop) = r.as_str()
                    && !map.contains_key(prop)
                {
                    errors.push((
                        path.to_string(),
                        format!("must have required property '{prop}'"),
                    ));
                }
            }
        }

        if let Some(deps) = obj.get("dependentRequired").and_then(|v| v.as_object()) {
            for (trigger, needed_val) in deps {
                if map.contains_key(trigger)
                    && let Some(arr) = needed_val.as_array()
                {
                    for item in arr {
                        if let Some(req_k) = item.as_str()
                            && !map.contains_key(req_k)
                        {
                            errors.push((
                                path.to_string(),
                                format!(
                                    "must have property {req_k} when property {trigger} is present"
                                ),
                            ));
                        }
                    }
                }
            }
        }

        if let Some(min_p) = obj.get("minProperties").and_then(as_usize_count)
            && map.len() < min_p
        {
            errors.push((
                path.to_string(),
                format!("must NOT have fewer than {min_p} properties"),
            ));
        }
        if let Some(max_p) = obj.get("maxProperties").and_then(as_usize_count)
            && map.len() > max_p
        {
            errors.push((
                path.to_string(),
                format!("must NOT have more than {max_p} properties"),
            ));
        }

        let props = obj.get("properties").and_then(|v| v.as_object());
        let pat_props = obj.get("patternProperties").and_then(|v| v.as_object());
        let compiled_pats: Vec<(PatternMatcher, &Value)> = pat_props
            .map(|pm| {
                pm.iter()
                    .filter_map(|(p, sub)| compile_schema_regex(p).ok().map(|m| (m, sub)))
                    .collect()
            })
            .unwrap_or_default();

        for (k, val) in map {
            let mut matched = false;
            if let Some(prop_schema) = props.and_then(|pm| pm.get(k)) {
                matched = true;
                validate_against(root, prop_schema, val, &join_ptr(path, k), errors);
            }
            for (matcher, sub) in &compiled_pats {
                if matcher.is_match(k) {
                    matched = true;
                    validate_against(root, sub, val, &join_ptr(path, k), errors);
                }
            }
            if !matched && let Some(ap) = obj.get("additionalProperties") {
                if ap == &Value::Bool(false) {
                    errors.push((
                        path.to_string(),
                        "must NOT have additional properties".to_string(),
                    ));
                } else if ap != &Value::Bool(true) {
                    validate_against(root, ap, val, &join_ptr(path, k), errors);
                }
            }
            if let Some(pn_schema) = obj.get("propertyNames") {
                let mut key_errs = Vec::new();
                validate_against(
                    root,
                    pn_schema,
                    &Value::String(k.clone()),
                    &join_ptr(path, k),
                    &mut key_errs,
                );
                if !key_errs.is_empty() {
                    errors.extend(key_errs);
                }
            }
        }
    }

    if let Some(arr) = instance.as_array() {
        if let Some(min_i) = obj.get("minItems").and_then(as_usize_count)
            && arr.len() < min_i
        {
            errors.push((
                path.to_string(),
                format!("must NOT have fewer than {min_i} items"),
            ));
        }
        if let Some(max_i) = obj.get("maxItems").and_then(as_usize_count)
            && arr.len() > max_i
        {
            errors.push((
                path.to_string(),
                format!("must NOT have more than {max_i} items"),
            ));
        }
        if obj.get("uniqueItems") == Some(&Value::Bool(true)) {
            'outer: for i in 0..arr.len() {
                for j in (i + 1)..arr.len() {
                    if deep_equal(&arr[i], &arr[j]) {
                        errors.push((
                            path.to_string(),
                            format!(
                                "must NOT have duplicate items (items ## {j} and {i} are identical)"
                            ),
                        ));
                        break 'outer;
                    }
                }
            }
        }
        let prefix = obj.get("prefixItems").and_then(|v| v.as_array());
        let items_schema = obj.get("items");
        for (idx, item) in arr.iter().enumerate() {
            let item_ptr = join_ptr(path, &idx.to_string());
            if let Some(pfx) = prefix
                && idx < pfx.len()
            {
                validate_against(root, &pfx[idx], item, &item_ptr, errors);
                continue;
            }
            if let Some(is) = items_schema {
                validate_against(root, is, item, &item_ptr, errors);
            }
        }
        if let Some(c_schema) = obj.get("contains") {
            let mut match_count = 0usize;
            for item in arr {
                let mut sub_errs = Vec::new();
                validate_against(root, c_schema, item, path, &mut sub_errs);
                if sub_errs.is_empty() {
                    match_count += 1;
                }
            }
            let min_c = obj.get("minContains").and_then(as_usize_count).unwrap_or(1);
            if match_count < min_c {
                errors.push((
                    path.to_string(),
                    format!("must contain at least {min_c} valid item(s)"),
                ));
            }
            if let Some(max_c) = obj.get("maxContains").and_then(as_usize_count)
                && match_count > max_c
            {
                errors.push((
                    path.to_string(),
                    format!("must contain at most {max_c} valid item(s)"),
                ));
            }
        }
    }

    if let Some(all_of) = obj.get("allOf").and_then(|v| v.as_array()) {
        for sub in all_of {
            validate_against(root, sub, instance, path, errors);
        }
    }

    if let Some(any_of) = obj.get("anyOf").and_then(|v| v.as_array()) {
        let mut branch_errs = Vec::new();
        let mut any_matched = false;
        for sub in any_of {
            let mut sub_errs = Vec::new();
            validate_against(root, sub, instance, path, &mut sub_errs);
            if sub_errs.is_empty() {
                any_matched = true;
                break;
            }
            branch_errs.extend(sub_errs);
        }
        if !any_matched {
            errors.extend(branch_errs);
            errors.push((path.to_string(), "must match a schema in anyOf".to_string()));
        }
    }

    if let Some(one_of) = obj.get("oneOf").and_then(|v| v.as_array()) {
        let mut branch_errs = Vec::new();
        let mut matches = 0usize;
        for sub in one_of {
            let mut sub_errs = Vec::new();
            validate_against(root, sub, instance, path, &mut sub_errs);
            if sub_errs.is_empty() {
                matches += 1;
            } else {
                branch_errs.extend(sub_errs);
            }
        }
        if matches == 0 {
            errors.extend(branch_errs);
            errors.push((
                path.to_string(),
                "must match exactly one schema in oneOf".to_string(),
            ));
        } else if matches > 1 {
            errors.push((
                path.to_string(),
                "must match exactly one schema in oneOf".to_string(),
            ));
        }
    }

    if let Some(not_schema) = obj.get("not") {
        let mut sub_errs = Vec::new();
        validate_against(root, not_schema, instance, path, &mut sub_errs);
        if sub_errs.is_empty() {
            errors.push((path.to_string(), "must NOT be valid".to_string()));
        }
    }

    if let Some(if_schema) = obj.get("if") {
        let mut if_errs = Vec::new();
        validate_against(root, if_schema, instance, path, &mut if_errs);
        if if_errs.is_empty() {
            if let Some(then_schema) = obj.get("then") {
                validate_against(root, then_schema, instance, path, errors);
            }
        } else if let Some(else_schema) = obj.get("else") {
            validate_against(root, else_schema, instance, path, errors);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compiles_and_validates_draft_2020_12_keywords() {
        let schema_val = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/test.schema.json",
            "$defs": {
                "tag": { "type": "string", "pattern": "^[a-z]+$" }
            },
            "type": "object",
            "additionalProperties": false,
            "required": ["name", "tags"],
            "properties": {
                "name": { "const": "loom" },
                "url": { "type": "string", "format": "uri" },
                "tags": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 2,
                    "uniqueItems": true,
                    "items": { "$ref": "#/$defs/tag" },
                    "contains": { "const": "core" },
                    "minContains": 1,
                    "maxContains": 1
                }
            },
            "if": { "properties": { "name": { "const": "loom" } }, "required": ["name"] },
            "then": { "required": ["url"] }
        });
        let cs = CompiledSchema::compile(&schema_val).expect("valid schema");
        assert!(cs.is_valid(&json!({
            "name": "loom",
            "url": "https://github.com/craigeous/loom",
            "tags": ["core", "rust"]
        })));
        let errs = cs.validate(&json!({
            "name": "other",
            "tags": ["rust", "rust"],
            "extra": true
        }));
        let msgs: Vec<String> = errs.iter().map(|(p, m)| format!("{p}:{m}")).collect();
        assert!(msgs.iter().any(|m| m == "/name:must be equal to constant"));
        assert!(
            msgs.iter()
                .any(|m| m == ":must NOT have additional properties")
        );
        assert!(
            msgs.iter()
                .any(|m| m.starts_with("/tags:must NOT have duplicate items"))
        );
    }

    #[test]
    fn rejects_invalid_type_and_broken_ref() {
        let bad_type = json!({"type": "definitely-not-a-type"});
        assert!(CompiledSchema::compile(&bad_type).is_err());

        let bad_ref = json!({"$ref": "#/$defs/missing"});
        assert!(CompiledSchema::compile(&bad_ref).is_err());
    }
}
