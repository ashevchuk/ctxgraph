//! Hides from the C and C++ parsers the macros they cannot read (design 5.4).

const ACCESS: [&[u8]; 3] = [b"public", b"protected", b"private"];
/// Qt's access sections: `public slots:` and `signals:`.
const SLOTS: [&[u8]; 2] = [b"Q_SLOTS", b"slots"];
const SIGNALS: [&[u8]; 2] = [b"Q_SIGNALS", b"signals"];
/// Without it, lowercase `slots` and `signals` are ordinary names.
const QT_CLASS: &[u8] = b"Q_OBJECT";

/// Qt's macros around a member's name and the types it takes, which are no
/// expression: `SIGNAL(clicked(bool))`.
const MEMBER_MACROS: [&[u8]; 2] = [b"SIGNAL", b"SLOT"];
/// A macro call of words that are no arguments.
const PROPERTY: &[u8] = b"Q_PROPERTY";
/// Part of the names of macros written in front of a declaration.
const DEPRECATED: &[u8] = b"DEPRECATED";

/// What a line means to the lines around it.
#[derive(Debug, Clone, Copy)]
enum Line<'a> {
    /// Blank, a comment or a preprocessor directive.
    Nothing,
    Code(&'a [u8]),
}

/// `source` of the same length with the macros blanked, or `None` if there
/// are none. With `qt`, Qt's access sections are rewritten too.
pub fn hide(source: &[u8], qt: bool) -> Option<Vec<u8>> {
    let mut hidden = None;
    let lines = code_lines(source);
    let mut before: &[u8] = b";";
    for (index, (start, line)) in lines.iter().enumerate() {
        let Line::Code(code) = line else {
            continue;
        };
        let after = || {
            lines[index + 1..].iter().find_map(|(_, line)| match line {
                Line::Code(code) => Some(*code),
                Line::Nothing => None,
            })
        };
        if is_macro_name(code) && stands_alone(before, code, after()) {
            let text = hidden.get_or_insert_with(|| source.to_vec());
            text[*start..start + code.len()].fill(b' ');
            continue;
        }
        if let Some(length) = declaration_prefix(code).filter(|_| begins_statement(before)) {
            let text = hidden.get_or_insert_with(|| source.to_vec());
            text[*start..start + length].fill(b' ');
        }
        if qt && let Some((range, replacement)) = qt_section(code, source) {
            let text = hidden.get_or_insert_with(|| source.to_vec());
            let range = start + range.start..start + range.end;
            text[range.clone()].fill(b' ');
            text[range.start..range.start + replacement.len()].copy_from_slice(replacement);
        }
        for range in macro_arguments(source, *start, code, qt) {
            let text = hidden.get_or_insert_with(|| source.to_vec());
            for byte in &mut text[range] {
                // Line breaks stay: positions are lines too.
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
        }
        before = code;
    }
    hidden
}

/// What to blank of the macro calls in the line `code`, which starts at
/// `start`.
fn macro_arguments(
    source: &[u8],
    start: usize,
    code: &[u8],
    qt: bool,
) -> Vec<std::ops::Range<usize>> {
    let mut found = Vec::new();
    for open in code.iter().enumerate().filter(|(_, b)| **b == b'(') {
        let before = &code[..open.0];
        let name_start = before
            .iter()
            .rposition(|&b| !is_name_byte(b))
            .map_or(0, |at| at + 1);
        let name = &before[name_start..];
        let open = start + open.0;
        if qt && MEMBER_MACROS.contains(&name) {
            let Some(inner) = find(&source[open + 1..], b"(").map(|at| open + 1 + at) else {
                continue;
            };
            let is_member = source[open + 1..inner].iter().all(|&b| is_name_byte(b));
            if let Some(close) = closing(source, inner).filter(|_| is_member) {
                found.push(inner + 1..close);
            }
        } else if (qt && name == PROPERTY)
            || (is_macro_name(name) && find(name, DEPRECATED).is_some())
        {
            found.extend(closing(source, open).map(|close| start + name_start..close + 1));
        }
    }
    found
}

/// The parenthesis that closes the one at `open`.
fn closing(source: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for (at, &byte) in source.iter().enumerate().skip(open) {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'"' => in_string = !in_string,
            b'(' if !in_string => depth += 1,
            b')' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// Every line with the offset of its first character that is not a space,
/// without trailing comments.
fn code_lines(source: &[u8]) -> Vec<(usize, Line<'_>)> {
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut in_comment = false;
    let mut directive_continues = false;
    for line in source.split_inclusive(|&byte| byte == b'\n') {
        let text = line.trim_ascii();
        let start = offset + (line.len() - line.trim_ascii_start().len());
        offset += line.len();

        let continues = text.ends_with(b"\\");
        let is_directive = directive_continues || (!in_comment && text.starts_with(b"#"));
        directive_continues = is_directive && continues;
        let code = if in_comment || is_directive || text.starts_with(b"//") {
            b""
        } else {
            without_comment(text)
        };
        if !is_directive {
            in_comment = is_open_comment(text, in_comment);
        }
        let line = if code.is_empty() {
            Line::Nothing
        } else {
            Line::Code(code)
        };
        lines.push((start, line));
    }
    lines
}

fn find(text: &[u8], wanted: &[u8]) -> Option<usize> {
    text.windows(wanted.len()).position(|part| part == wanted)
}

fn without_comment(text: &[u8]) -> &[u8] {
    let end = [b"//", b"/*"]
        .iter()
        .filter_map(|opening| find(text, *opening))
        .min()
        .unwrap_or(text.len());
    text[..end].trim_ascii_end()
}

fn is_open_comment(line: &[u8], mut open: bool) -> bool {
    let mut rest = line;
    loop {
        let wanted: &[u8] = if open { b"*/" } else { b"/*" };
        match find(rest, wanted) {
            Some(at) if open || find(&rest[..at], b"//").is_none() => {
                rest = &rest[at + wanted.len()..];
                open = !open;
            }
            _ => return open,
        }
    }
}

fn is_macro_name(code: &[u8]) -> bool {
    code.len() > 1
        && code[0].is_ascii_uppercase()
        && code
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether what comes after the line `before` begins a new statement.
fn begins_statement(before: &[u8]) -> bool {
    let follows_macro_call = || {
        before.ends_with(b")")
            && before
                .iter()
                .position(|&b| b == b'(')
                .is_some_and(|open| is_macro_name(&before[..open]))
    };
    matches!(before.last(), Some(b'{' | b'}' | b';' | b':')) || follows_macro_call()
}

/// The length of the macro in front of a declaration, such as `LIB_INLINE`
/// in `LIB_INLINE Type name()`.
fn declaration_prefix(code: &[u8]) -> Option<usize> {
    let length = code.iter().position(|&b| !is_name_byte(b))?;
    let name = &code[..length];
    if !is_macro_name(name) || !name.contains(&b'_') || !code[length].is_ascii_whitespace() {
        return None;
    }
    let rest = code[length..].trim_ascii_start();
    let mut depth = 0_usize;
    let type_end = rest.iter().position(|&b| {
        match b {
            b'<' => depth += 1,
            b'>' => depth = depth.saturating_sub(1),
            _ => return depth == 0 && !is_name_byte(b) && b != b':',
        }
        false
    })?;
    let (type_name, declared) = rest.split_at(type_end);
    // `UNIT_TYPE const limit;` starts with a type.
    let is_qualifier = matches!(type_name, b"const" | b"volatile");
    let declared = declared.trim_ascii_start();
    let declared = &declared[declared
        .iter()
        .take_while(|b| matches!(b, b'*' | b'&' | b' '))
        .count()..];
    let names_something = declared
        .first()
        .is_some_and(|&b| is_name_byte(b) && !b.is_ascii_digit());
    (!type_name.is_empty() && !is_qualifier && names_something).then_some(length)
}

/// Whether the macro between these lines is a statement of its own, not an
/// enumerator, an operand or the type of what the next line declares.
fn stands_alone(before: &[u8], name: &[u8], after: Option<&[u8]>) -> bool {
    let Some(after) = after else {
        return begins_statement(before);
    };
    let ends_statement = match after[0] {
        b'}' => !before.ends_with(b"{"),
        b'~' | b'[' | b':' => true,
        first => is_name_byte(first),
    };
    // `BOOL` above `run(int x)` is its return type; `Q_OBJECT` above a
    // constructor is not.
    let called = after.iter().position(|&b| !is_name_byte(b));
    let is_type = !name.contains(&b'_') && called.is_some_and(|at| after[at] == b'(');
    begins_statement(before) && ends_statement && !is_type
}

/// The part of `private slots:` or `signals:` to replace, and with what.
fn qt_section<'r>(code: &[u8], source: &[u8]) -> Option<(std::ops::Range<usize>, &'r [u8])> {
    let before_colon = code[..code.iter().position(|&b| b == b':')?].trim_ascii_end();
    let is_known = |word: &[u8], names: [&[u8]; 2]| {
        word == names[0] || (word == names[1] && find(source, QT_CLASS).is_some())
    };
    if is_known(before_colon, SIGNALS) {
        return Some((0..before_colon.len(), b"public"));
    }
    let word_start = before_colon.iter().rposition(|&b| !is_name_byte(b))? + 1;
    let (access, word) = before_colon.split_at(word_start);
    (ACCESS.contains(&access.trim_ascii()) && is_known(word, SLOTS))
        .then_some((word_start..before_colon.len(), b""))
}

#[cfg(test)]
mod tests {
    use super::hide;

    fn hidden(source: &str) -> String {
        let hidden = hide(source.as_bytes(), true).unwrap_or_else(|| source.into());
        assert_eq!(hidden.len(), source.len());
        String::from_utf8(hidden).unwrap()
    }

    #[test]
    fn macros_that_stand_alone_are_blanked() {
        for (source, expected) in [
            (
                "class A {\n\tQ_OBJECT\n\npublic:\n",
                "class A {\n\t        \n\npublic:\n",
            ),
            (
                "LIB_BEGIN // x\nint a;\nLIB_END",
                "          // x\nint a;\n       ",
            ),
            (
                "#include <a>\nLIB_BEGIN\nclass B;",
                "#include <a>\n         \nclass B;",
            ),
            ("{\n  Q_OBJECT\n  A(int);", "{\n          \n  A(int);"),
            (
                "Q_DISABLE_COPY(A)\nQ_OBJECT\nint b;",
                "Q_DISABLE_COPY(A)\n        \nint b;",
            ),
        ] {
            assert_eq!(hidden(source), expected);
        }
    }

    #[test]
    fn a_macro_in_front_of_a_declaration_is_blanked() {
        for (source, expected) in [
            (
                "LIB_INLINE a::B<int, C> name() const;",
                "           a::B<int, C> name() const;",
            ),
            ("{\n  LIB_API void *name();", "{\n          void *name();"),
        ] {
            assert_eq!(hidden(source), expected);
        }
    }

    #[test]
    fn names_that_mean_something_stay() {
        for source in [
            "UNIT_TYPE value;",
            "UNIT_TYPE const value = 1;",
            "UNIT_TYPE *value;",
            "x = a +\n  SOME_VALUE b c;",
            "enum E {\n  ONE\n};",
            "enum E {\n  ONE,\n  TWO\n};",
            "x = a |\n  FLAG\n  ;",
            "BOOL\nrun(int x) {}",
            "#define X \\\n  BODY\nint a;",
            "/*\nTITLE\n*/\nint a;",
            "int signals: 3;",
            "signals:\n  next();",
        ] {
            assert_eq!(hidden(source), source);
        }
    }

    #[test]
    fn arguments_that_are_no_expressions_are_blanked() {
        for (source, expected) in [
            (
                "connect(a, SIGNAL(moved(int, int)), b, SLOT(go()));",
                "connect(a, SIGNAL(moved(        )), b, SLOT(go()));",
            ),
            (
                "{\n  Q_PROPERTY(int x\n  READ x)\n  int x();",
                "{\n                  \n         \n  int x();",
            ),
            (
                "{\n  LIB_DEPRECATED(\"use (b\") void a();",
                "{\n                           void a();",
            ),
        ] {
            assert_eq!(hidden(source), expected);
        }
        let definition = "#define LIB_DEPRECATED(m) [[deprecated(m)]]\n";
        assert_eq!(hidden(definition), definition);
    }

    #[test]
    fn qt_sections_become_plain_access_sections() {
        assert_eq!(
            hidden("{\nQ_OBJECT\nprivate slots:\nint a;\nsignals:\nprotected Q_SLOTS :"),
            "{\n        \nprivate      :\nint a;\npublic :\nprotected         :"
        );
    }
}
