# What src/deluge/gui/l10n/CMakeLists.txt does: a library of the strings the UI shows, some of them generated from a
# JSON file for each language.

def _l10n(ctx):
    made = []
    for path in ctx.attrs.languages:
        name = path.split("/")[-1].removesuffix(".json")
        file = "g_" + name + ".cpp"
        folder = ctx.run(
            ctx.name + "_" + name,
            run = ["{python}", ctx.attrs.script, path, "{out}/" + file],
            inputs = [ctx.attrs.script, path],
            outputs = [file],
        )
        made.append(folder + "/" + file)
    ctx.library(
        ctx.name,
        sources = made + ctx.attrs.sources,
        use = ctx.attrs.use,
        optimize = "size",
        deps = ctx.attrs.deps,
        public = {"include_dirs": ctx.attrs.include_dirs},
    )

l10n = rule(
    implementation = _l10n,
    attrs = {
        "languages": attr.sources(),
        "script": attr.source(),
        "sources": attr.sources(),
        "use": attr.list(default = []),
        "deps": attr.targets(default = []),
        "include_dirs": attr.folders(default = []),
    },
)
