# What every rule file can use.

def _attribute(type):
    def make(default = None):
        return struct(type = type, default = default)
    return make

attr = struct(
    text = _attribute("text"),
    list = _attribute("list"),
    source = _attribute("source"),
    sources = _attribute("sources"),
    folders = _attribute("folders"),
    targets = _attribute("targets"),
    option = _attribute("option"),
)

def rule(implementation, attrs = {}, must_be_claimed = []):
    return struct(is_rule = True, implementation = implementation, attrs = attrs, must_be_claimed = must_be_claimed)

def call_rule(rule, name, folder, attrs, options):
    def run(command, run, outputs, inputs = [], depfile = None):
        full = name + "." + command
        robin_target("command", full, {"run": run, "outputs": outputs, "inputs": inputs, "depfile": depfile})
        return "{" + full + "}"

    rule.implementation(struct(
        name = name,
        folder = folder,
        attrs = struct(**{k: struct(**v) if k in options else v for k, v in attrs.items()}),
        write = robin_write,
        run = run,
        library = lambda name, **settings: robin_target("library", name, settings),
        executable = lambda name, **settings: robin_target("executable", name, settings),
        test = lambda name, **settings: robin_target("test", name, settings),
        product = lambda name, **settings: robin_target("product", name, settings),
    ))
