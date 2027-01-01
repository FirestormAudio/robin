//! Products: what commands make from programs and link lists.
mod common;
use common::{Space, stderr};

/// The fixture with a program `prog` and the product `pack`, whose table `text` is.
fn with(text: &str) -> Space {
    let s = Space::small();
    s.put("robin.toml", &format!("{}\n[tool.sh]\nfind = [\"sh\"]\n", s.read("robin.toml")));
    s.put("prog/robin.toml", "[executable.prog]\nsources = [\"main.cpp\"]\n");
    s.put("prog/main.cpp", "int main() { return 0; }\n");
    s.put("pack/robin.toml", text);
    s
}

fn refused(text: &str, args: &[&str], what: &str) {
    let s = with(text);
    let out = s.try_build(args);
    assert_eq!(out.status.code(), Some(2), "{text}\n{}", stderr(&out));
    assert!(stderr(&out).contains(what), "{text}\n{}", stderr(&out));
}

/// The table of `pack` with these `outputs`.
fn pack(outputs: &str) -> String {
    format!("[product.pack]\nrun = [\"{{sh}}\", \"pack.sh\", \"{{prog}}\", \"{{out}}\"]\noutputs = {outputs}\n")
}

#[test]
fn mistakes_in_a_product_are_named() {
    let fine = pack("[\"a.bin\"]");
    for (text, what) in [
        (pack("[]"), "pack/robin.toml: product `pack`: it needs `outputs`"),
        (pack("[\"../x\"]"), "pack/robin.toml: product `pack`: `../x` leaves the folder of outputs"),
        (pack("[\"a.bin\", \"./a.bin\"]"), "product `pack`: `a.bin` is twice in `outputs`"),
        (
            pack("[\"a\", \"a/b\"]"),
            "`a/b`, an output of product `pack`, is inside `a`, which is an output of product `pack`",
        ),
        (pack("[\"prog\"]"), "product `pack`: `prog` is the output of executable `prog`"),
        (
            pack("[\"prog/a\"]"),
            "`prog/a`, an output of product `pack`, is inside `prog`, which is the output of executable `prog`",
        ),
        (fine.replace("{prog}", "{nothing}"), "product `pack`: there is nothing called `nothing`"),
        (format!("{fine}env.A = \"{{nothing}}\"\n"), "product `pack`: there is nothing called `nothing`"),
        (fine.replace("{prog}", "{text}"), "product `pack`: there is nothing called `text`"),
        (format!("{fine}only = [\"nowhere\"]\n"), "product `pack`: only: `nowhere` is not a platform"),
        ("[product.pack]\nrun = []\noutputs = [\"a\"]\n".into(), "product `pack`: it needs a program in `run`"),
        (format!("{fine}[library.pack]\nsources = []\n"), "target `pack` is declared in both"),
        (
            format!("{fine}{}", fine.replace("product.pack", "product.two")),
            "products `pack` and `two` both write `a.bin`",
        ),
        (format!("{fine}[test.t]\nrun = \"prog\"\noutput = \"a.bin\"\n"), "`a.bin` is an output of test `t`"),
    ] {
        refused(&text, &["debug"], what);
    }
}

#[test]
fn jobs_is_robins_own_name() {
    let s = with(&pack("[\"a.bin\"]"));
    s.put("robin.toml", &format!("{}\n[option.jobs]\ndefault = \"1\"\n", s.read("robin.toml")));
    let out = s.try_build(&["debug"]);
    assert!(stderr(&out).contains("`jobs` cannot be the name of an option"), "{}", stderr(&out));
}

#[test]
fn a_build_has_a_product_if_it_has_what_that_needs() {
    let only = format!("{}only = [\"debug\"]\n", pack("[\"a.bin\"]"));
    refused(&only, &["release:pack"], "`pack` is not in the build `release`, only in debug");
    let s = with(&pack("[\"a.bin\"]"));
    s.edit("prog/robin.toml", "sources", "only = [\"debug\"]\nsources");
    let out = s.try_build(&["release:pack"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("`prog` is not in the build `release`, only in debug"), "{}", stderr(&out));
    refused(&pack("[\"a.bin\"]"), &["debug:pick"], "there is no target `pick`");
}
