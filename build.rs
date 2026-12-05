use std::path::Path;

fn explicit_linker_from_flags<'a>(mut args: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut found = None;
    while let Some(arg) = args.next() {
        if let Some(rest) = arg.strip_prefix("-Clinker=") {
            found = Some(rest.to_string());
        } else if arg == "-C"
            && let Some(next) = args.next()
            && let Some(rest) = next.strip_prefix("linker=")
        {
            found = Some(rest.to_string());
        }
    }
    found
}

fn is_direct_linker(linker: &str) -> bool {
    let name = Path::new(linker).file_name().and_then(|s| s.to_str()).unwrap_or(linker);
    matches!(name, "rust-lld" | "lld" | "ld.lld" | "ld" | "ld.bfd" | "ld.gold" | "mold")
        || name.ends_with("-ld")
        || name.ends_with(".lld")
}

/// True when the active linker is invoked directly (`rust-lld` / `ld.lld` / `ld`) rather than through a GCC-compatible
/// compiler driver (`cc`, `gcc`, `clang`, `musl-gcc`, etc.).
fn uses_direct_linker() -> bool {
    let from_flags = if let Ok(encoded) = std::env::var("CARGO_ENCODED_RUSTFLAGS") {
        explicit_linker_from_flags(encoded.split('\x1f'))
    } else if let Ok(raw) = std::env::var("RUSTFLAGS") {
        explicit_linker_from_flags(raw.split_ascii_whitespace())
    } else {
        None
    };
    if let Some(linker) = from_flags {
        return is_direct_linker(&linker);
    }
    if let Ok(target) = std::env::var("TARGET") {
        let key = format!("CARGO_TARGET_{}_LINKER", target.to_ascii_uppercase().replace('-', "_"));
        println!("cargo:rerun-if-env-changed={key}");
        if let Ok(linker) = std::env::var(&key)
            && !linker.is_empty()
        {
            return is_direct_linker(&linker);
        }
    }
    if let Ok(linker) = std::env::var("RUSTC_LINKER")
        && !linker.is_empty()
    {
        return is_direct_linker(&linker);
    }
    // Our `.cargo/config.toml` sets `linker = "rust-lld"` for `x86_64-unknown-linux-musl` (and Rust's default musl
    // targets use self-contained `rust-lld` directly unless overridden above).
    std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("musl")
}

fn main() {
    println!("cargo:rerun-if-env-changed=FRN_SLIM");
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=RUSTFLAGS");
    println!("cargo:rerun-if-env-changed=RUSTC_LINKER");
    println!("cargo:rerun-if-changed=contrib/no-unwind.ld");
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    let slim = std::env::var("FRN_SLIM").as_deref() == Ok("1");
    if release
        && slim
        && let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR")
    {
        if uses_direct_linker() {
            println!("cargo:rustc-link-arg-bins=--no-eh-frame-hdr");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--no-eh-frame-hdr");
        }
        println!("cargo:rustc-link-arg-bins=-T{dir}/contrib/no-unwind.ld");
    }
}
