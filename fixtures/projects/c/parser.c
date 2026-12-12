#include "tok.h"
#include <string.h>

struct parser {
    int pos;
};

static void advance(struct parser *p, int by) {
    p->pos += by;
}

int parse(struct parser *p, const char *input) {
    token toks[16];
    int n = tokenize(input, toks);
    advance(p, n);
    return (int)strlen(input);
}
