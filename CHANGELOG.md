# Changelog

All notable changes to Robin. Entries under **Changed** and **Removed** may need changes to a workspace.

## Unreleased

The first version. It builds libraries, executables, plugins and link lists from C++23 and C++26 modules, C and assembly,
and Rust libraries through Cargo. It uses Clang or, on Linux, GCC.
`[product.<name>]` makes files from programs and link lists with a command. Nothing else that can stand in braces may
be called `jobs`, and a link list may not have the name of an option, a dependency, a command, a tool or a program.
`robin check` finds mistakes in all builds without compiling, and `robin check --fix` adds missing dependencies.
`robin compdb --build-database` also writes a build database as in P2977R2, which is experimental.
