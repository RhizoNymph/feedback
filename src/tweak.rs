//! Live tweaking of numbers in shader and script source (ADR-59): finding the numeric literals,
//! stepping and writing them back, and turning one into a knob.

use std::ops::Range;

/// The uniform a dragged shader number is read from while it's dragged.
pub const UNIFORM: &str = "feedback_tweak";

/// A numeric literal in source text.
#[derive(Clone, Debug, PartialEq)]
pub struct Literal {
    /// Byte range, including a unary minus in front of it.
    pub range: Range<usize>,
    pub value: f64,
    /// Written without a point or exponent (an `int` in GLSL).
    pub int: bool,
    /// Digits after the point as written.
    pub decimals: usize,
    /// `f` or `lf` after a float, kept when it's rewritten.
    pub suffix: &'static str,
}

fn ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Every numeric literal outside comments, in order.
pub fn literals(text: &str) -> Vec<Literal> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i += 2;
            continue;
        }
        if ident_char(c) && !c.is_ascii_digit() {
            // An identifier (which may contain digits: vec3, iChannel0).
            while i < b.len() && ident_char(b[i]) {
                i += 1;
            }
            continue;
        }
        let starts = c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit));
        let after_ident = i > 0 && (ident_char(b[i - 1]) || b[i - 1] == b'.');
        if !starts || after_ident {
            i += 1;
            continue;
        }
        let start = i;
        if c == b'0' && matches!(b.get(i + 1), Some(b'x' | b'X')) {
            while i < b.len() && ident_char(b[i]) {
                i += 1;
            }
            continue;
        }
        let mut int = true;
        let mut decimals = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i < b.len() && b[i] == b'.' {
            int = false;
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
                decimals += 1;
            }
        }
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            let mut j = i + 1;
            if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                int = false;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        let number_end = i;
        let suffix = if text[i..].starts_with("lf") || text[i..].starts_with("LF") {
            i += 2;
            "lf"
        } else if i < b.len() && (b[i] == b'f' || b[i] == b'F') {
            i += 1;
            "f"
        } else if i < b.len() && (b[i] == b'u' || b[i] == b'U') {
            // Unsigned: not tweakable.
            i += 1;
            while i < b.len() && ident_char(b[i]) {
                i += 1;
            }
            continue;
        } else {
            ""
        };
        if i < b.len() && ident_char(b[i]) {
            while i < b.len() && ident_char(b[i]) {
                i += 1;
            }
            continue;
        }
        let Ok(mut value) = text[start..number_end].parse::<f64>() else { continue };
        let int = int && suffix.is_empty();
        let mut from = start;
        if let Some(minus) = unary_minus(b, start) {
            from = minus;
            value = -value;
        }
        out.push(Literal { range: from..i, value, int, decimals, suffix });
    }
    out
}

/// The index of a `-` right before `at` (spaces allowed) that negates it rather than subtracts.
fn unary_minus(b: &[u8], at: usize) -> Option<usize> {
    let mut j = at;
    while j > 0 && b[j - 1] == b' ' {
        j -= 1;
    }
    if j == 0 || b[j - 1] != b'-' {
        return None;
    }
    let minus = j - 1;
    let mut k = minus;
    while k > 0 && matches!(b[k - 1], b' ' | b'\t' | b'\n' | b'\r') {
        k -= 1;
    }
    if k == 0 {
        return Some(minus);
    }
    let p = b[k - 1];
    if b"(,=+-*/%?:<>!&|^[{};".contains(&p) {
        // `x--1.0` is a decrement, not a negative literal.
        return (p != b'-' || k != minus).then_some(minus);
    }
    // `return -1.0`
    let word_end = k;
    let mut w = k;
    while w > 0 && ident_char(b[w - 1]) {
        w -= 1;
    }
    (&b[w..word_end] == b"return").then_some(minus)
}

/// The literal at byte `offset` (inside it or just after it).
pub fn literal_at(text: &str, offset: usize) -> Option<Literal> {
    literals(text).into_iter().find(|l| l.range.start <= offset && offset <= l.range.end)
}

/// How much the value moves per pixel dragged, fixed for the whole drag: the third
/// significant digit for floats (100 pixels move the leading digit by one), one per five
/// pixels for small ints.
pub fn step(lit: &Literal) -> f64 {
    let mag = |v: f64| if v == 0.0 { 1.0 } else { 10f64.powf(v.abs().log10().floor()) };
    if lit.int {
        (mag(lit.value) / 10.0).max(1.0) / 5.0
    } else {
        mag(lit.value) / 100.0
    }
}

/// The value after dragging `dx` pixels from `from` (`fine` divides the speed by ten).
pub fn dragged(lit: &Literal, from: f64, dx: f64, fine: bool) -> f64 {
    let v = from + dx * step(lit) * if fine { 0.1 } else { 1.0 };
    if lit.int { v.round() } else { v }
}

/// `value` written like `lit` was, precise enough to show a one-pixel step.
pub fn format(lit: &Literal, value: f64, fine: bool, before: Option<u8>) -> String {
    let mut s = if lit.int {
        format!("{}", value.round() as i64)
    } else {
        let st = step(lit) * if fine { 0.1 } else { 1.0 };
        let need = (-st.log10()).ceil().clamp(0.0, 7.0) as usize;
        let d = lit.decimals.max(need).max(1);
        let s = format!("{value:.d$}");
        // Never "-0.000".
        let s = if s.trim_start_matches('-').chars().all(|c| c == '0' || c == '.') { s.trim_start_matches('-').to_string() } else { s };
        format!("{s}{}", lit.suffix)
    };
    if s.starts_with('-') && matches!(before, Some(b'-' | b'+')) {
        s = format!("({s})");
    }
    s
}

/// The byte before the literal, which decides whether a negative value needs brackets.
pub fn byte_before(text: &str, lit: &Literal) -> Option<u8> {
    lit.range.start.checked_sub(1).map(|i| text.as_bytes()[i])
}

/// What a source the literal is in: a node's shader or a script.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Shader,
    Script,
}

/// Turning a literal into a knob.
#[derive(Clone, Debug, PartialEq)]
pub struct Promotion {
    pub name: String,
    pub value: f32,
    pub min: f32,
    pub max: f32,
    /// Text edits, from the last in the text to the first (so applying them in order keeps
    /// the earlier ranges valid).
    pub edits: Vec<(Range<usize>, String)>,
}

/// A round number at least `x` (1, 2 or 5 times a power of ten).
fn nice(x: f64) -> f64 {
    let m = 10f64.powf(x.log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|k| k * m).find(|v| *v >= x * 0.999).unwrap_or(10.0 * m)
}

/// The knob's range for a starting value: zero to twice it, rounded.
pub fn range_for(v: f64) -> (f32, f32) {
    if v > 0.0 {
        (0.0, nice(2.0 * v) as f32)
    } else if v < 0.0 {
        (-nice(-2.0 * v) as f32, 0.0)
    } else {
        (-1.0, 1.0)
    }
}

fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let b = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            if ident_char(b[i]) && (i == 0 || !ident_char(b[i - 1])) {
                let s = i;
                while i < b.len() && ident_char(b[i]) {
                    i += 1;
                }
                return Some((s, &text[s..i]));
            }
            i += 1;
        }
        None
    })
}

fn uses_word(text: &str, w: &str) -> bool {
    words(text).any(|(_, x)| x == w)
}

/// Whether `name` is assigned anywhere except at byte `except` (its declaration).
fn assigned(text: &str, name: &str, except: usize) -> bool {
    let b = text.as_bytes();
    words(text).filter(|(at, w)| *w == name && *at != except).any(|(at, w)| {
        let mut j = at + w.len();
        while j < b.len() && b[j] == b' ' {
            j += 1;
        }
        let rest = &text[j..];
        let before = text[..at].trim_end();
        (rest.starts_with('=') && !rest.starts_with("=="))
            || ["+=", "-=", "*=", "/=", "++", "--"].iter().any(|op| rest.starts_with(op))
            || before.ends_with("++")
            || before.ends_with("--")
            || rest.starts_with('.') // a swizzle could be assigned; be safe
    })
}

/// Brace depth at byte `at` (0 at file scope), ignoring comments well enough for GLSL.
fn depth_at(text: &str, at: usize) -> i32 {
    let mut d = 0;
    let mut in_line_comment = false;
    let b = text.as_bytes();
    for i in 0..at.min(b.len()) {
        match b[i] {
            b'\n' => in_line_comment = false,
            b'/' if b.get(i + 1) == Some(&b'/') => in_line_comment = true,
            b'{' if !in_line_comment => d += 1,
            b'}' if !in_line_comment => d -= 1,
            _ => {}
        }
    }
    d
}

/// Where a script's new `uniform` line goes: after its last top-level uniform, or before the
/// first line that isn't a comment or blank.
fn uniform_insert_at(text: &str) -> usize {
    let mut at = 0;
    let mut last_uniform = None;
    let mut first_code = None;
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("uniform ") && depth_at(text, at) == 0 {
            last_uniform = Some(at + line.len());
        }
        if first_code.is_none() && !(t.is_empty() || t.starts_with("//")) {
            first_code = Some(at);
        }
        at += line.len();
    }
    last_uniform.or(first_code).unwrap_or(0)
}

/// `[const] float NAME = <literal>;` around the literal: the statement's range and NAME.
fn declaration(text: &str, lit: &Literal) -> Option<(Range<usize>, String, usize)> {
    let line_start = text[..lit.range.start].rfind('\n').map_or(0, |i| i + 1);
    let head = &text[line_start..lit.range.start];
    let t = head.trim_start();
    let t = t.strip_prefix("const ").map(str::trim_start).unwrap_or(t);
    let t = t.strip_prefix("float ")?.trim_start();
    let name_len = t.bytes().take_while(|c| ident_char(*c)).count();
    if name_len == 0 {
        return None;
    }
    let name = &t[..name_len];
    if t[name_len..].trim() != "=" {
        return None;
    }
    let rest = &text[lit.range.end..];
    let semi = rest.find(|c: char| c != ' ')?;
    if !rest[semi..].starts_with(';') {
        return None;
    }
    let stmt_start = line_start + (head.len() - head.trim_start().len());
    let name_at = line_start + head.find(name).unwrap();
    Some((stmt_start..lit.range.end + semi + 1, name.to_string(), name_at))
}

/// The variable assigned on the literal's line (`col.r = ... 0.5`), to name its knob after.
fn assigned_name(text: &str, lit: &Literal) -> Option<String> {
    let line_start = text[..lit.range.start].rfind('\n').map_or(0, |i| i + 1);
    let head = &text[line_start..lit.range.start];
    let b = head.as_bytes();
    let eq = (0..b.len()).rev().find(|&i| {
        b[i] == b'=' && b.get(i + 1) != Some(&b'=') && (i == 0 || !b"=!<>".contains(&b[i - 1]))
    })?;
    let lhs = head[..eq].trim_end().trim_end_matches(['+', '-', '*', '/']).trim_end();
    let lhs = lhs.split('.').next()?.trim_end();
    let name: String = lhs.rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next()?.to_string();
    (!name.is_empty() && !name.as_bytes()[0].is_ascii_digit()).then_some(name)
}

/// Turns `lit` into a knob. A `float NAME = <literal>;` that's never reassigned becomes the
/// knob NAME itself (the declaration goes; in a script a global one becomes the `uniform`
/// line); any other literal is replaced by a new knob named after what it's assigned to.
/// `taken` says whether a name is already in use outside this text (other params).
pub fn promote(text: &str, lit: &Literal, lang: Lang, taken: impl Fn(&str) -> bool) -> Promotion {
    let value = lit.value;
    let (min, max) = range_for(value);
    let uniform_line = |name: &str| format!("uniform float {name}; // {} .. {} = {}", fmt_num(min), fmt_num(max), fmt_num(value as f32));

    if let Some((stmt, name, name_at)) = declaration(text, lit) {
        let used_elsewhere = taken(&name) || words(text).any(|(at, w)| w == name && at < name_at && depth_at(text, at) == 0);
        if !used_elsewhere && !assigned(text, &name, name_at) {
            let global = depth_at(text, stmt.start) == 0;
            let edits = if lang == Lang::Script && global {
                vec![(stmt, uniform_line(&name))]
            } else {
                let mut edits = vec![(remove_statement(text, stmt), String::new())];
                if lang == Lang::Script {
                    let at = uniform_insert_at(text);
                    edits.push((at..at, format!("{}\n", uniform_line(&name))));
                }
                edits
            };
            return Promotion { name, value: value as f32, min, max, edits };
        }
    }

    let base = assigned_name(text, lit).map_or("k".to_string(), |n| format!("{n}_k"));
    let name = std::iter::once(base.clone())
        .chain((2..).map(|i| format!("{base}{i}")))
        .find(|n| !uses_word(text, n) && !taken(n))
        .unwrap();
    let use_ = if lit.int { format!("int({name})") } else { name.clone() };
    let mut edits = vec![(lit.range.clone(), use_)];
    if lang == Lang::Script {
        let at = uniform_insert_at(text);
        edits.push((at..at, format!("{}\n", uniform_line(&name))));
    }
    edits.sort_by(|a, b| b.0.start.cmp(&a.0.start));
    Promotion { name, value: value as f32, min, max, edits }
}

/// A statement's range widened to its whole line when nothing else is on it.
fn remove_statement(text: &str, stmt: Range<usize>) -> Range<usize> {
    let line_start = text[..stmt.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[stmt.end..].find('\n').map_or(text.len(), |i| stmt.end + i + 1);
    let alone = text[line_start..stmt.start].trim().is_empty() && text[stmt.end..line_end].trim().is_empty();
    if alone { line_start..line_end } else { stmt }
}

/// A short number for a range comment: `2`, `0.5`, `-0.25`.
pub fn fmt_num(v: f32) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.into() }
}

/// Applies `edits` (last first, as `promote` orders them).
pub fn apply(text: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut s = text.to_string();
    for (r, t) in edits {
        s.replace_range(r.clone(), t);
    }
    s
}

/// `text` with `lit` replaced by a uniform (`int(...)` for an int).
pub fn substituted(text: &str, lit: &Literal, uniform: &str) -> String {
    let use_ = if lit.int { format!("int({uniform})") } else { format!("({uniform})") };
    apply(text, &[(lit.range.clone(), use_)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(text: &str) -> Vec<(String, f64, bool)> {
        literals(text).into_iter().map(|l| (text[l.range.clone()].to_string(), l.value, l.int)).collect()
    }

    #[test]
    fn finds_literals_but_not_identifiers_or_comments() {
        let src = "vec3 c = vec3(0.5, -1.0, .25) * iChannel0; // 7.0\nfloat x = a-2.0 + 3e-2 + 4.0f; /* 9 */ int n = 8;\nreturn -1.5;";
        assert_eq!(
            vals(src),
            vec![
                ("0.5".into(), 0.5, false),
                ("-1.0".into(), -1.0, false),
                (".25".into(), 0.25, false),
                ("2.0".into(), 2.0, false),
                ("3e-2".into(), 0.03, false),
                ("4.0f".into(), 4.0, false),
                ("8".into(), 8.0, true),
                ("-1.5".into(), -1.5, false),
            ]
        );
        assert!(vals("x1 + vec2(1) + 0x1F + 3u + a.5").iter().all(|v| v.0 == "1"));
    }

    #[test]
    fn drags_and_formats() {
        let lit = &literals("a = 0.32;")[0];
        assert!((step(lit) - 0.001).abs() < 1e-12);
        let v = dragged(lit, lit.value, 100.0, false);
        assert_eq!(format(lit, v, false, None), "0.420");
        assert_eq!(format(lit, dragged(lit, lit.value, -1000.0, false), false, Some(b'-')), "(-0.680)");
        let int = &literals("for (int i = 0; i < 8; i++)")[1];
        assert_eq!(format(int, dragged(int, int.value, 12.0, false), false, None), "10");
        let zero = &literals("x = 0.0;")[0];
        assert_eq!(format(zero, dragged(zero, zero.value, 0.0, false), false, None), "0.00");
        assert_eq!(format(zero, -0.0001, false, None), "0.00");
    }

    #[test]
    fn promotes_a_declaration_to_a_knob_of_the_same_name() {
        let src = "void mainImage() {\n    float r0 = 0.32;\n    x = r0 * 2.0;\n}\n";
        let lit = &literals(src)[0];
        let p = promote(src, lit, Lang::Shader, |_| false);
        assert_eq!((p.name.as_str(), p.min, p.max), ("r0", 0.0, 1.0));
        assert_eq!(apply(src, &p.edits), "void mainImage() {\n    x = r0 * 2.0;\n}\n");

        // Reassigned: it stays, and the literal becomes a new knob.
        let src = "void f() {\n    float r = 0.5;\n    r += 1.0;\n}\n";
        let p = promote(src, &literals(src)[0], Lang::Shader, |_| false);
        assert_eq!(p.name, "r_k");
        assert_eq!(apply(src, &p.edits), "void f() {\n    float r = r_k;\n    r += 1.0;\n}\n");
    }

    #[test]
    fn script_knobs_become_uniform_lines() {
        let src = "// a script\nuniform float g; // 0..1 = 0.5\nfloat speed = 2.0;\nvoid update(float dt) {\n    y += 3.0 * dt;\n}\n";
        let lits = literals(src);
        let p = promote(src, &lits[0], Lang::Script, |_| false);
        assert_eq!(p.name, "speed");
        assert!(apply(src, &p.edits).contains("\nuniform float speed; // 0 .. 5 = 2\nvoid update"));
        let p = promote(src, &lits[1], Lang::Script, |_| false);
        assert_eq!(p.name, "y_k");
        let out = apply(src, &p.edits);
        assert!(out.contains("uniform float g; // 0..1 = 0.5\nuniform float y_k; // 0 .. 10 = 3\nfloat speed"), "{out}");
        assert!(out.contains("y += y_k * dt;"));
        // Taken names are skipped.
        let p = promote(src, &lits[1], Lang::Script, |n| n == "y_k");
        assert_eq!(p.name, "y_k2");
    }

    #[test]
    fn substitutes_a_uniform() {
        let src = "for (int i = 0; i < 8; i++) { a = b-0.5; }";
        let lits = literals(src);
        assert_eq!(substituted(src, &lits[1], "u"), "for (int i = 0; i < int(u); i++) { a = b-0.5; }");
        assert_eq!(substituted(src, &lits[2], "u"), "for (int i = 0; i < 8; i++) { a = b-(u); }");
    }
}
