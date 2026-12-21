//! Random bytes for values that must not be guessable from a program's input.
//!
//! Natively this is the host's operating-system random source through
//! `getrandom`. `wasm32-unknown-unknown` has no OS source, so the module imports
//! one function from its host (`wasm/redblue.js` fills the slice from
//! `crypto.getRandomValues`), keeping the reader-handle serial unguessable in
//! the playground as well as in the native binary.

#[cfg(not(target_arch = "wasm32"))]
pub fn fill(bytes: &mut [u8]) -> Result<(), String> {
    getrandom::fill(bytes).map_err(|error| error.to_string())
}

#[cfg(target_arch = "wasm32")]
pub fn fill(bytes: &mut [u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }
    #[link(wasm_import_module = "redblue_host")]
    unsafe extern "C" {
        fn random_fill(ptr: *mut u8, len: usize) -> i32;
    }
    // SAFETY: `ptr` and `len` describe the live mutable slice `bytes`, and the
    // host writes at most `len` bytes into it and answers 0 on success.
    let status = unsafe { random_fill(bytes.as_mut_ptr(), bytes.len()) };
    if status == 0 {
        Ok(())
    } else {
        Err("the host's random source is unavailable".to_string())
    }
}
