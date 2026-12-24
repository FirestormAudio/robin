module greet;

std::string greet(std::string_view name) {
	return std::format("{}, {}!", GREETING, name);
}
