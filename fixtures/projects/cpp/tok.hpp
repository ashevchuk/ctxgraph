#include <string>
#include <vector>

namespace text {
struct Token {
    std::string text;
};

std::vector<Token> tokenize(const std::string &input);
}
