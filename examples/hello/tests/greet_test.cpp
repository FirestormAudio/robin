import std;
import greet;

int main(int, char** args) {
	return greet("Robin") == args[1] ? 0 : 1;
}
