#include "tok.hpp"

namespace text {
class Base {
public:
    virtual ~Base() = default;
};

class Parser : public Base {
public:
    int parse(const std::string &input);

private:
    void advance(int by) { pos_ += by; }
    int pos_ = 0;
};

int Parser::parse(const std::string &input) {
    auto tokens = tokenize(input);
    advance(static_cast<int>(tokens.size()));
    return pos_;
}
}
