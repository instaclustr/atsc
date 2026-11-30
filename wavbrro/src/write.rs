/*
Copyright 2024 NetApp, Inc.

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    https://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
*/

use std::fs;
use std::io;
use std::path::Path;

/// Magic header that precedes every WAVBRRO body on disk.
pub const WAVBRRO_HEADER: [u8; 12] = *b"WBRO0000WBRO";

/// Writes `header + content` to `file_path`, returning IO errors to the caller.
pub fn try_write_wavbrro_file(file_path: &Path, content: &[u8]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(WAVBRRO_HEADER.len() + content.len());
    bytes.extend_from_slice(&WAVBRRO_HEADER);
    bytes.extend_from_slice(content);
    fs::write(file_path, bytes)
}

/// Panicking variant of [`try_write_wavbrro_file`].
pub fn write_wavbrro_file(file_path: &Path, content: &[u8]) {
    try_write_wavbrro_file(file_path, content).expect("Can't write WAVBRRO file!");
}
