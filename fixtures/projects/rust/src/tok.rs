pub struct Token {
    pub text: String,
}

pub fn tokenize(input: &str) -> Vec<Token> {
    input
        .split_whitespace()
        .map(|w| Token { text: w.to_owned() })
        .collect()
}
