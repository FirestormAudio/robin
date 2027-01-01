# Changelog

All notable changes to Robin. Entries under **Changed** and **Removed** may need changes to a workspace.

## Unreleased

The first version. It builds libraries, executables, plugins and link lists from C++23 and C++26 modules, C and assembly,
and Rust libraries through Cargo. It uses Clang or, on Linux, GCC.
`robin check` finds mistakes in all builds without compiling, and `robin check --fix` adds missing dependencies.
`robin test <build> <program>` runs the tests of a program, and a name that fits none gets suggestions.
On Linux and Windows, builds start less at once if other programs leave little memory free.
`robin compdb --build-database` also writes a build database as in P2977R2, which is experimental.
