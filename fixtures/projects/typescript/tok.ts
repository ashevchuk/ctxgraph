export interface Token {
  text: string;
}

export function tokenize(source: string): Token[] {
  return source.split(/\s+/).map((text) => ({ text }));
}
