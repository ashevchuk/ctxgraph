typedef struct {
    const char *text;
} token;

int tokenize(const char *input, token *out);
