from tok import tokenize
import os.path

LIMIT = 100


class Base:
    pass


class Parser(Base):
    def __init__(self):
        self.pos = 0

    def parse(self, source):
        tokens = tokenize(source)
        self.advance(len(tokens))
        return self.pos

    def advance(self, by):
        self.pos += by
