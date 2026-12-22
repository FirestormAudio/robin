// As much of the standard library as the fixture `small` needs.
export module std;

export namespace std {
struct string {
	char text[32] = {};
};

template <class... Arguments>
string format(const char* pattern, Arguments...) {
	string made;
	for (int i = 0; pattern[i] && i < 31; ++i) {
		made.text[i] = pattern[i];
	}
	return made;
}
} // namespace std
