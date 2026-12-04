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

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::wavbrro::{Error, check_file_header};
use crate::write::FILE_HEADER;

fn read_header(file: &mut File) -> io::Result<[u8; FILE_HEADER.len()]> {
    let mut header = [0u8; FILE_HEADER.len()];
    file.read_exact(&mut header)?;
    Ok(header)
}

/// Returns `true` only for files with the current `WBRO0001WBRO` header, the
/// same check `WavBrro::from_file` applies. Files with the legacy `0000`
/// marker or any other marker return `false`.
pub fn is_wavbrro_file(file_path: &Path) -> io::Result<bool> {
    let mut file = File::open(file_path)?;
    let header = read_header(&mut file)?;
    Ok(check_file_header(&header).is_ok())
}

/// Reads the body that follows the 12-byte header. Fails with
/// [`io::ErrorKind::InvalidData`] when the header is not the current
/// `WBRO0001WBRO`, matching `WavBrro::from_file`.
pub fn read_wavbrro_file(file_path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(file_path)?;
    let header = read_header(&mut file)?;
    check_file_header(&header)
        .map_err(|error: Error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;
    Ok(contents)
}
