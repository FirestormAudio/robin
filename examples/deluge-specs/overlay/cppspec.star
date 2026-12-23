# What deluge_specs_driver in tests/support/cmake/specs.cmake does: one program for a folder's specs, and one test for
# each of them.

# What every program is given, as deluge_specs_driver does.
_DEPS = [
    "spec_main",
    "contract",
    "numeric",
    "containers",
    "concurrency",
    "text",
    "dsp_core",
    "dsp_vector",
    "dsp_drivers",
    "dsp_fixed",
    "log",
    "etl",
    "third_party",
]

_MAIN = """// `<program> <spec> [CppSpec options]` runs the spec whose file is named <spec>.cpp.
#include <cstdio>
#include <cstring>

%s

namespace {

struct SpecEntry {
	const char* name;
	int (*run)(int, char**);
};

constexpr SpecEntry kSpecs[] = {
%s
};

} // namespace

int main(int argc, char** argv) {
	if (argc >= 2) {
		for (const SpecEntry& spec : kSpecs) {
			if (std::strcmp(argv[1], spec.name) == 0) {
				return spec.run(argc - 1, argv + 1);
			}
		}
		std::fprintf(stderr, "%%s: no spec named %%s\\n", argv[0], argv[1]);
	}
	std::fprintf(stderr, "the specs:\\n");
	for (const SpecEntry& spec : kSpecs) {
		std::fprintf(stderr, "  %%s\\n", spec.name);
	}
	return 1;
}
"""

def _specs(ctx):
    stems = [path.split("/")[-1].removesuffix(".cpp") for path in ctx.attrs.sources]
    main = ctx.write("main.cpp", _MAIN % (
        "\n".join(["int " + stem + "(int, char**);" for stem in stems]),
        "\n".join(['\t{"' + stem + '", &' + stem + "}," for stem in stems]),
    ))
    ctx.executable(
        ctx.name,
        sources = [main] + ctx.attrs.sources + ctx.attrs.support,
        defines = ['GOLDEN_ROOT="tests/golden"'] + ctx.attrs.defines,
        use = ctx.attrs.use,
        flags = ctx.attrs.flags + [
            "-Wno-missing-template-arg-list-after-template-kw",
            "-Wno-dollar-in-identifier-extension",
        ],
        include_dirs = [ctx.folder, "tests"] + ctx.attrs.include_dirs,
        deps = _DEPS + ctx.attrs.deps,
        link_whole = ctx.attrs.link_whole,
    )
    for stem in stems:
        name = ctx.name + "." + stem if stem in ctx.attrs.shared_names else stem
        ctx.test(name, run = ctx.name, args = [stem, "--verbose"], labels = ctx.attrs.labels)

specs = rule(
    implementation = _specs,
    attrs = {
        "sources": attr.sources(),
        # Other sources of the program.
        "support": attr.sources(default = []),
        "defines": attr.list(default = []),
        "flags": attr.list(default = []),
        "use": attr.list(default = []),
        "include_dirs": attr.folders(default = []),
        "deps": attr.targets(default = []),
        "link_whole": attr.targets(default = []),
        "labels": attr.list(default = []),
        # Specs of which another program has one with the same name. Their tests are called <program>.<spec>.
        "shared_names": attr.list(default = []),
    },
    # A spec that no program has would look like one that passed.
    must_be_claimed = ["tests/unit/**/*_spec.cpp"],
)
