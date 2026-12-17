//! Tells C++ from C in `.h` files (design 5.14).

/// Whether `source` holds something only C++ allows.
pub fn is_cpp(source: &[u8]) -> bool {
    let mut scanner = Scanner { source, at: 0 };
    let mut earlier = Token::Punctuation(b';');
    let mut before = earlier;
    let Some(mut token) = scanner.next() else {
        return false;
    };
    loop {
        if matches!(token, Token::Include(header) if is_standard_cpp_header(header)) {
            return true;
        }
        let Some(after) = scanner.next() else {
            return false;
        };
        if is_cpp_sign([earlier, before, token, after]) {
            return true;
        }
        earlier = before;
        before = token;
        token = after;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a [u8]),
    /// The text after `#include`.
    Include(&'a [u8]),
    /// `::`
    Scope,
    /// A number, string or character.
    Literal,
    Punctuation(u8),
}

/// Whether the third of four tokens in a row is a sign of C++.
fn is_cpp_sign([earlier, before, token, after]: [Token<'_>; 4]) -> bool {
    // Objective-C has `@class Name;`, and any keyword of C++ can name a
    // member in C.
    if matches!(before, Token::Punctuation(b'@' | b'.' | b'>')) {
        return false;
    }
    match token {
        Token::Word(b"class" | b"namespace" | b"using") => matches!(after, Token::Word(_)),
        Token::Word(b"template") => after == Token::Punctuation(b'<'),
        // `unsigned private : 1;` is a bit field.
        Token::Word(b"public" | b"private" | b"protected") => {
            after == Token::Punctuation(b':')
                && matches!(before, Token::Punctuation(b'{' | b'}' | b';' | b':'))
        }
        // `enum Name : Type`, which C has only since C23 and its grammar
        // does not read.
        Token::Punctuation(b':') => {
            [earlier, before].contains(&Token::Word(b"enum")) && matches!(after, Token::Word(_))
        }
        // `const Type &name`
        Token::Punctuation(b'&') => {
            earlier == Token::Word(b"const") && matches!(before, Token::Word(_))
        }
        // Assembly operands also follow `::`, but a string precedes it.
        Token::Scope => matches!((before, after), (Token::Word(_), Token::Word(_))),
        _ => false,
    }
}

/// `<string>` or `<type_traits>`; C's standard headers end in `.h`.
fn is_standard_cpp_header(include: &[u8]) -> bool {
    let Some(rest) = include.strip_prefix(b"<") else {
        return false;
    };
    let name = rest.split(|&b| b == b'>').next().unwrap_or_default();
    name.len() < rest.len() && !name.is_empty() && name.iter().all(|&b| is_word_byte(b))
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Reads tokens, leaving out comments and preprocessor lines other than
/// includes.
struct Scanner<'a> {
    source: &'a [u8],
    at: usize,
}

impl<'a> Scanner<'a> {
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.source.get(self.at + ahead).copied()
    }

    /// Moves past the bytes `matches` accepts and returns them.
    fn take_while(&mut self, matches: impl Fn(u8) -> bool) -> &'a [u8] {
        let rest = &self.source[self.at..];
        let length = rest.iter().position(|&b| !matches(b)).unwrap_or(rest.len());
        self.at += length;
        &rest[..length]
    }

    fn skip_block_comment(&mut self) {
        self.at += 2;
        let rest = &self.source[self.at..];
        self.at += rest
            .windows(2)
            .position(|pair| pair == b"*/")
            .map_or(rest.len(), |end| end + 2);
    }

    /// Moves to the end of the line, past line breaks escaped with `\`.
    fn skip_line(&mut self) {
        loop {
            let line = self.take_while(|b| b != b'\n');
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if !line.ends_with(b"\\") || self.at == self.source.len() {
                return;
            }
            self.at += 1;
        }
    }

    /// An unclosed quote (an apostrophe in `#error`-like text) ends with its
    /// line.
    fn skip_quoted(&mut self, quote: u8) {
        self.at += 1;
        while let Some(byte) = self.peek(0) {
            match byte {
                b'\\' => self.at += 2,
                b'\n' => return,
                _ => {
                    self.at += 1;
                    if byte == quote {
                        return;
                    }
                }
            }
        }
        self.at = self.source.len();
    }

    fn directive(&mut self) -> Option<Token<'a>> {
        self.at += 1;
        self.take_while(|b| b == b' ' || b == b'\t');
        let name = self.take_while(is_word_byte);
        self.take_while(|b| b == b' ' || b == b'\t');
        let start = self.at;
        self.skip_line();
        matches!(name, b"include").then(|| Token::Include(&self.source[start..self.at]))
    }
}

impl<'a> Iterator for Scanner<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let byte = self.peek(0)?;
            match (byte, self.peek(1)) {
                (b'/', Some(b'*')) => self.skip_block_comment(),
                (b'/', Some(b'/')) => self.skip_line(),
                (b'#', _) => {
                    if let Some(include) = self.directive() {
                        return Some(include);
                    }
                }
                (b'"' | b'\'', _) => {
                    self.skip_quoted(byte);
                    return Some(Token::Literal);
                }
                (b':', Some(b':')) => {
                    self.at += 2;
                    return Some(Token::Scope);
                }
                (b'0'..=b'9', _) => {
                    self.take_while(|b| is_word_byte(b) || b == b'\'');
                    return Some(Token::Literal);
                }
                _ if is_word_byte(byte) => return Some(Token::Word(self.take_while(is_word_byte))),
                _ => {
                    self.at += 1;
                    if !byte.is_ascii_whitespace() {
                        return Some(Token::Punctuation(byte));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn what_only_cpp_allows_is_recognized() {
        for source in [
            "class Lexer;",
            "class API Lexer {\n};",
            "enum class Color { Red };",
            "namespace text {\n}",
            "namespace a::b {}",
            "template <typename T> struct Box;",
            "using Name = int;",
            "using namespace std;",
            "struct S {\nprivate:\n  int a;\n};",
            "struct S { int a; public: int b; };",
            "void f(std::string name);",
            "int Lexer::count;",
            "#include <string>\nstruct S;",
            "void load(const Document &doc);",
            "enum : uint8_t { A };",
            "enum Kind : uint8_t { A };",
            "#  include <type_traits> // traits",
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint f(void);\n#ifdef __cplusplus\n}\nclass S;\n#endif",
            "int a = 1'000; class S;",
            "#define A \\\n  b\nclass S;",
        ] {
            assert!(is_cpp(source.as_bytes()), "{source}");
        }
    }

    #[test]
    fn what_only_looks_like_cpp_is_not() {
        for source in [
            "",
            "#",
            "#include",
            "#include <stdio.h>\n#include \"string\"\n#include <sys/types.h>\n#include <string",
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\nint f(void);\n#ifdef __cplusplus\n}\n#endif",
            "// class Lexer;\n/* namespace text {} */ int a;",
            "/* never closed class Lexer;",
            "const char *s = \"class Lexer; std::string\";",
            "const char *s = \"a \\\" class B;\";",
            "#define MAKE(name) class name; \\\n  namespace name {}\nint a;",
            "struct s { int class; int namespace, using; };",
            "int v = s->class + s.template < 3;",
            "struct s { unsigned private : 1; unsigned public: 2; };",
            "static inline void f(void) { __asm__(\"nop\" :: \"r\"(x)); }",
            "static inline void f(void) { __asm__(\"nop\" :: [x] \"r\"(x)); }",
            "@class Lexer;",
            "struct s { enum kind a : 3; enum kind : 2; };",
            "int f(const int a) { return a & b && g((const int *) &a); }",
        ] {
            assert!(!is_cpp(source.as_bytes()), "{source}");
        }
    }

    proptest! {
        #[test]
        fn any_bytes_are_scanned_to_the_end(source in prop::collection::vec(
            prop::sample::select(b"a:<>#/*'\"\\\n\r 1{;\xff".to_vec()), 0..60,
        )) {
            is_cpp(&source);
        }
    }
}
