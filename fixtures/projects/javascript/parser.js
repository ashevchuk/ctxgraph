import { tokenize } from "./tok.js";

class Base {}

export class Parser extends Base {
  constructor() {
    super();
    this.pos = 0;
  }

  parse(source) {
    const tokens = tokenize(source);
    this.advance(tokens.length);
    return this.pos;
  }

  advance(by) {
    this.pos += by;
  }
}

export const helper = () => 1;
