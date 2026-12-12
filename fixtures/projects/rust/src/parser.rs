use crate::tok::tokenize;

pub struct Parser {
    pos: usize,
}

impl Parser {
    pub fn new() -> Self {
        Parser { pos: 0 }
    }

    pub fn parse(&mut self, input: &str) -> usize {
        let tokens = tokenize(input);
        self.advance(tokens.len());
        self.pos
    }

    fn advance(&mut self, by: usize) {
        self.pos += by;
    }
}

pub trait Visit {
    fn visit(&self);
}

impl Visit for Parser {
    fn visit(&self) {}
}

mod helpers {
    pub fn helper() -> u32 {
        1
    }
}
