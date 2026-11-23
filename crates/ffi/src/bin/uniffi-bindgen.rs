//! Kotlin bindings from the built library (library mode needs an unstripped
//! build): `cargo run -p cdrack-ffi --features cli --bin uniffi-bindgen --
//! generate --library target/debug/libcdrack_ffi.so --language kotlin --out-dir <dir>`.
fn main() {
    uniffi::uniffi_bindgen_main()
}
