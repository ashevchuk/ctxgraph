export class Token {
  constructor(text) {
    this.text = text;
  }
}

export function tokenize(source) {
  return source.split(/\s+/).map((w) => new Token(w));
}
