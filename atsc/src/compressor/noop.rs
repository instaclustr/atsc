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

use super::{BinConfig, Compressor, CompressorResult, decode_payload};
use crate::{
    decoder::Decoder,
    error::{DecodeError, reserve_decode},
};
use bincode::{Decode, Encode};
use log::{debug, info};

// Lossless payloads use a new ID so that payloads written by 0.7 (ID 250, rounded i64 values)
// are rejected with a clear error instead of being misread as f64 samples.
const NOOP_COMPRESSOR_ID: u8 = 249;

/// Stores samples verbatim. Lossless: decoding returns exactly the encoded values.
#[derive(Encode, Decode, PartialEq, Debug, Clone)]
pub struct Noop {
    pub id: u8,
    pub data: Vec<f64>,
}

impl Noop {
    pub fn new(sample_count: usize) -> Self {
        debug!("Noop compressor");
        Noop {
            id: NOOP_COMPRESSOR_ID,
            data: Vec::with_capacity(sample_count),
        }
    }

    pub fn compress(&mut self, data: &[f64]) {
        self.data = data.to_vec();
        debug!(
            "Compressed {} elements into {} elements!",
            data.len(),
            self.data.len()
        );
    }

    /// Receives a data stream and generates a Noop
    pub fn decompress(data: &[u8]) -> Self {
        Self::try_decompress(data).expect("failed to decompress Noop payload")
    }

    pub fn try_decompress(data: &[u8]) -> Result<Self, DecodeError> {
        let noop: Self = decode_payload(data, "Noop payload")?;
        if noop.id != NOOP_COMPRESSOR_ID {
            return Err(DecodeError::InvalidFrame {
                codec: Compressor::Noop,
                reason: format!(
                    "expected compressor ID {NOOP_COMPRESSOR_ID}, found {}",
                    noop.id
                ),
            });
        }
        Ok(noop)
    }

    /// This function transforms the structure in a Binary stream to be appended to the frame
    pub fn to_bytes(&self) -> Vec<u8> {
        let config = BinConfig::get();
        bincode::encode_to_vec(self, config).unwrap()
    }

    pub fn to_data(&self, _frame_size: usize) -> Vec<f64> {
        self.data.clone()
    }

    pub(crate) fn append_to_data(
        &self,
        _frame_size: usize,
        _decoder: &mut Decoder,
        output: &mut Vec<f64>,
    ) -> Result<(), DecodeError> {
        reserve_decode(output, self.data.len(), "Noop output")?;
        output.extend_from_slice(&self.data);
        Ok(())
    }
}

pub fn noop(data: &[f64]) -> Vec<u8> {
    info!("Initializing Noop Compressor");
    let mut c = Noop::new(data.len());
    c.compress(data);
    c.to_bytes()
}

pub fn noop_compressor(data: &[f64]) -> CompressorResult {
    info!("Initializing bounded Noop Compressor");
    let mut compressor = Noop::new(data.len());
    compressor.compress(data);
    // Samples are stored verbatim, so the reconstruction error is exactly zero.
    CompressorResult::new(compressor.to_bytes(), 0.0)
}

pub fn noop_to_data(sample_number: usize, compressed_data: &[u8]) -> Vec<f64> {
    let c = Noop::decompress(compressed_data);
    let mut decoder = Decoder::new();
    let mut output = Vec::with_capacity(c.data.len());
    c.append_to_data(sample_number, &mut decoder, &mut output)
        .expect("failed to allocate Noop output");
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_noop() {
        let vector1 = vec![1.0, 1.0, 1.0, 1.0, 1.0];
        assert_eq!(noop(&vector1)[..2], [249, 5]);
    }

    #[test]
    fn test_compression() {
        let vector1 = vec![1.0, 1.0, 1.0, 1.0, 1.0];
        let mut c = Noop::new(vector1.len());
        c.compress(&vector1);
        let bin_data = c.to_bytes();
        let c2 = Noop::decompress(&bin_data);

        assert_eq!(c.clone(), c2);
    }

    #[test]
    fn test_decompression() {
        let vector1 = vec![1.0, 2.0, 3.0, 4.0, 1.0];
        let n = noop(&vector1);
        assert_eq!(noop_to_data(vector1.len(), &n), vector1);
    }

    #[test]
    fn test_lossless_fractional_values() {
        let input = [0.37, 0.5, -2.75, 1e-9, 123456.789];
        let bytes = noop(&input);
        assert_eq!(noop_to_data(input.len(), &bytes), input);
        assert_eq!(noop_compressor(&input).error, 0.0);
    }

    #[test]
    fn test_legacy_payload_id_is_rejected() {
        let mut bytes = noop(&[1.0]);
        bytes[0] = 250;
        assert!(Noop::try_decompress(&bytes).is_err());
    }
}
