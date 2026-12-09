//! Build the bundled delimited grammars and route native allocations through the worker arena.

fn main() {
    let grammars = "src/syntax/grammars/delimited";
    println!("cargo:rerun-if-changed={grammars}");
    cc::Build::new()
        .std("c11")
        .include(grammars)
        .file(format!("{grammars}/csv/parser.c"))
        .file(format!("{grammars}/tsv/parser.c"))
        .compile("ede_delimited_grammars");

    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    for name in ["malloc", "calloc", "realloc", "free"] {
        let argument = match target.as_str() {
            "macos" => format!("-Wl,-alias,_ede_{name},_{name}"),
            "linux" => format!("-Wl,--wrap={name}"),
            _ => continue,
        };
        println!("cargo:rustc-link-arg-bin=ede={argument}");
    }
}
