// Adapted from the tests of the crate tapo 0.13.0, Copyright (c) 2022-2025 Mihai Dinculescu, under the MIT licence.
// See THIRD-PARTY-NOTICES.md.

use sha2::{Digest, Sha256};

pub fn md5(data: &[u8]) -> [u8; 16] {
    md5::Md5::digest(data).into()
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    sha1::Sha1::digest(data).into()
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
