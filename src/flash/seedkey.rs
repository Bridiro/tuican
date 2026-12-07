//! Seed/key through the same shared library BootCommander loads with `-sk`,
//! so a board's existing key algorithm works unchanged.

use std::path::Path;

use super::FlashError;

/// `XCP_ComputeKeyFromSeed(resource, seedLen, seed, &keyLen, key)`, returning
/// 0 when it produced a key.
type ComputeKey = unsafe extern "C" fn(u8, u8, *const u8, *mut u8, *mut u8) -> u32;

pub fn compute(lib: &Path, resource: u8, seed: &[u8]) -> Result<Vec<u8>, FlashError> {
    let fail = |what: String| FlashError::Other(format!("seed/key {}: {what}", lib.display()));
    let seed_len = u8::try_from(seed.len()).map_err(|_| fail("seed too long".into()))?;
    // SAFETY: loading runs the library's initialisers. It is the key library
    // the user named, the one BootCommander would load for the same board.
    let library = unsafe { libloading::Library::new(lib) }.map_err(|e| fail(e.to_string()))?;
    // SAFETY: the symbol has this signature in every OpenBLT key library.
    let compute: libloading::Symbol<ComputeKey> =
        unsafe { library.get(b"XCP_ComputeKeyFromSeed\0") }.map_err(|e| fail(e.to_string()))?;
    let mut key = [0u8; 255];
    let mut key_len = key.len() as u8;
    // SAFETY: the seed is `seed_len` bytes and the key buffer holds the
    // `key_len` bytes we tell the function it may write.
    let rc = unsafe {
        compute(
            resource,
            seed_len,
            seed.as_ptr(),
            &mut key_len,
            key.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(fail(format!("no key for this seed (returned {rc})")));
    }
    Ok(key[..key_len as usize].to_vec())
}
