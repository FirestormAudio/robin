# Hello

A module, a program that imports it and `std`, and a test:

```sh
robin build debug
.robin/out/debug/hello Robin
robin test debug
```

Robin looks for Clang in `/usr`. If yours is somewhere else, set `HELLO_LLVM` to the folder that holds `bin/clang++`.
