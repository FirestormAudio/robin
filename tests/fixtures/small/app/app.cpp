import std;
import text;

std::string greet() {
	return std::format("{} {} {}", GREETING, length(GREETING), loud);
}
