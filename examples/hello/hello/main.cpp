import std;
import greet;

int main(int count, char** args) {
	std::println("{}", greet(count > 1 ? args[1] : "world"));
}
