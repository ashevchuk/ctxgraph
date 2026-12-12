import { tokenize, Token } from "./tok";

export interface Visitor {
  visit(token: Token): void;
}

abstract class Base {
  abstract reset(): void;
}

export class Parser extends Base implements Visitor {
  private pos = 0;

  parse(source: string): number {
    const tokens: Token[] = tokenize(source);
    this.advance(tokens.length);
    return this.pos;
  }

  visit(token: Token): void {}

  reset(): void {
    this.pos = 0;
  }

  private advance(by: number): void {
    this.pos += by;
  }
}

export namespace Util {
  export function helper(): number {
    return 1;
  }
}
