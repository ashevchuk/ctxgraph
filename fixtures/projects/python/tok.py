class Token:
    def __init__(self, text):
        self.text = text


def tokenize(source):
    return [Token(w) for w in source.split()]
