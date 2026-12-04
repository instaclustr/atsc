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

use crate::decoder::Decoder;
use crate::error::{DecodeError, reserve_decode};
use crate::optimizer::utils::{Bitdepth, DataStats};
use crate::utils::{DECIMAL_PRECISION, error::calculate_error, round_and_limit_f64, round_f64};

use super::{BinConfig, Compressor, CompressorResult, decode_payload};
use bincode::{
    Decode, Encode, de::Decoder as BincodeDecoder, error::DecodeError as BincodeDecodeError,
};
use log::{debug, info, trace};
use splines::{Interpolation, Key, Spline};

const POLYNOMIAL_COMPRESSOR_ID: u8 = 0;
const IDW_COMPRESSOR_ID: u8 = 1;
const MAX_V1_POINT_COUNT: usize = 131_072;
const POINT_COUNT_LIMIT_ERROR: &str = "Polynomial/IDW point count exceeds BRO v1 maximum";
const POINT_RESERVE_ERROR: &str = "failed to reserve Polynomial/IDW point storage";

#[derive(Encode, Decode, Default, Debug, Clone, PartialEq)]
pub enum PolynomialType {
    #[default]
    Polynomial = 0,
    Idw = 1,
}

#[derive(Encode, Decode, Default, Debug, Clone)]
pub enum Method {
    #[default]
    CatmullRom,
    Idw,
}

#[derive(PartialEq, Debug, Clone)]
pub struct Polynomial {
    pub id: PolynomialType,
    pub data_points: Vec<f64>,
    pub min: f64,
    pub max: f64,
    pub point_step: u8,
    pub error: Option<f64>,
    pub bitdepth: Bitdepth,
}

impl Encode for Polynomial {
    fn encode<__E: ::bincode::enc::Encoder>(
        &self,
        encoder: &mut __E,
    ) -> Result<(), ::bincode::error::EncodeError> {
        Encode::encode(&self.id, encoder)?;
        Encode::encode(&self.bitdepth, encoder)?;
        match &self.bitdepth {
            Bitdepth::U8 => {
                debug!("Encoding as u8");
                let vec_u8: Vec<u8> = self.data_points.iter().map(|f| *f as u8).collect();
                Encode::encode(&vec_u8, encoder)?;
            }
            Bitdepth::I16 => {
                debug!("Encoding as i16");
                let vec_i16: Vec<i16> = self.data_points.iter().map(|f| *f as i16).collect();
                Encode::encode(&vec_i16, encoder)?;
            }
            Bitdepth::I32 => {
                debug!("Encoding as i32");
                let vec_i32: Vec<i32> = self.data_points.iter().map(|f| *f as i32).collect();
                Encode::encode(&vec_i32, encoder)?;
            }
            Bitdepth::F64 => {
                debug!("Encoding as f64");
                Encode::encode(&self.data_points, encoder)?;
            }
        }
        Encode::encode(&self.min, encoder)?;
        Encode::encode(&self.max, encoder)?;
        Encode::encode(&self.point_step, encoder)?;
        Ok(())
    }
}

impl Decode for Polynomial {
    fn decode<__D: ::bincode::de::Decoder>(
        decoder: &mut __D,
    ) -> Result<Self, ::bincode::error::DecodeError> {
        decode_polynomial(decoder)
    }
}

impl<'__de> ::bincode::BorrowDecode<'__de> for Polynomial {
    fn borrow_decode<__D: ::bincode::de::BorrowDecoder<'__de>>(
        decoder: &mut __D,
    ) -> Result<Self, ::bincode::error::DecodeError> {
        decode_polynomial(decoder)
    }
}

fn decode_polynomial<D: BincodeDecoder>(decoder: &mut D) -> Result<Polynomial, BincodeDecodeError> {
    let id = Decode::decode(decoder)?;
    let bitdepth = Decode::decode(decoder)?;
    let point_count = decode_point_count(decoder)?;
    let data_points = match bitdepth {
        Bitdepth::U8 => {
            debug!("Decoding as u8");
            decode_points::<D, u8>(decoder, point_count, |value| value as f64)?
        }
        Bitdepth::I16 => {
            debug!("Decoding as i16");
            decode_points::<D, i16>(decoder, point_count, |value| value as f64)?
        }
        Bitdepth::I32 => {
            debug!("Decoding as i32");
            decode_points::<D, i32>(decoder, point_count, |value| value as f64)?
        }
        Bitdepth::F64 => {
            debug!("Decoding as f64");
            decode_points::<D, f64>(decoder, point_count, |value| value)?
        }
    };
    let min = Decode::decode(decoder)?;
    let max = Decode::decode(decoder)?;
    let point_step = Decode::decode(decoder)?;

    Ok(Polynomial {
        id,
        bitdepth,
        data_points,
        min,
        max,
        point_step,
        error: None,
    })
}

fn decode_point_count<D: BincodeDecoder>(decoder: &mut D) -> Result<usize, BincodeDecodeError> {
    let encoded = u64::decode(decoder)?;
    let point_count = checked_v1_point_count(encoded)?;
    decoder.claim_container_read::<f64>(point_count)?;
    Ok(point_count)
}

fn checked_v1_point_count(encoded: u64) -> Result<usize, BincodeDecodeError> {
    let point_count =
        usize::try_from(encoded).map_err(|_| BincodeDecodeError::OutsideUsizeRange(encoded))?;
    if point_count > MAX_V1_POINT_COUNT {
        return Err(BincodeDecodeError::Other(POINT_COUNT_LIMIT_ERROR));
    }
    Ok(point_count)
}

fn decode_points<D, T>(
    decoder: &mut D,
    point_count: usize,
    widen: impl Fn(T) -> f64,
) -> Result<Vec<f64>, BincodeDecodeError>
where
    D: BincodeDecoder,
    T: Decode,
{
    let mut points = Vec::new();
    points
        .try_reserve(point_count)
        .map_err(|_| BincodeDecodeError::Other(POINT_RESERVE_ERROR))?;
    for _ in 0..point_count {
        decoder.unclaim_bytes_read(std::mem::size_of::<f64>());
        points.push(widen(T::decode(decoder)?));
    }
    Ok(points)
}

impl Polynomial {
    pub fn new(
        sample_count: usize,
        min: f64,
        max: f64,
        ptype: PolynomialType,
        bitdepth: Bitdepth,
    ) -> Self {
        debug!("Polynomial compressor: min:{min} max:{max}, Type: {ptype:?}");
        Polynomial {
            id: ptype,
            min,
            max,
            data_points: Vec::with_capacity(sample_count),
            // Minimum step is always 1
            point_step: 1,
            error: None,
            bitdepth,
        }
    }

    fn get_method(&self) -> Method {
        match self.id {
            PolynomialType::Idw => Method::Idw,
            PolynomialType::Polynomial => Method::CatmullRom,
        }
    }

    pub fn compress_bounded(&mut self, data: &[f64], max_err: f64) {
        if self.max == self.min {
            debug!("Same max and min, we're done here!");
            return;
        }
        // TODO: Big one, read below
        // To reduce error we add more points to the polynomial, but, we also might add residuals
        // each residual is 1/data_length * 100% less compression, each jump is 5% less compression.
        // We can do the math and pick the one which fits better.
        let method = self.get_method();
        let data_len = data.len();
        let baseline_points = if 3 >= (data_len / 100) {
            3
        } else {
            data_len / 100
        };
        // Variables for the error control loop
        let mut current_err = max_err + 1.0;
        let mut jump: usize = 0;
        let mut iterations = 0;
        // Locking max target error precision to 0.1%
        let target_error = round_f64(max_err, 3);
        while target_error < round_f64(current_err, 4) {
            trace!(
                "Method: {method:?} Iterations: {iterations} Error: {current_err} Target: {target_error}"
            );
            iterations += 1;
            self.compress_hinted(data, baseline_points + jump);
            let out_data = match method {
                Method::CatmullRom => self.polynomial_to_data(data_len),
                Method::Idw => self.idw_to_data(data_len),
            };
            trace!("Calculated Values: {out_data:?}");
            trace!("Data Values: {data:?}");
            current_err = calculate_error(data, &out_data);
            trace!("Current Err: {current_err}");
            // Max iterations is 18 (We start at 10%, we can go to 95% and 1% at a time)
            match iterations {
                // We should always increase by 1 in worst case
                1..=17 => jump += (data_len / 10).max(1),
                18..=22 => jump += (data_len / 100).max(1),
                // No more jumping, but we landed right in the end
                _ if target_error > round_f64(current_err, 4) => break,
                // We can't hit the target, store everything
                _ => {
                    self.compress_hinted(data, data_len);
                    // if we store everything, there is no error
                    current_err = 0.0;
                    break;
                }
            }
            if self.data_points.len() == data_len {
                // Storing the whole thing anyway...
                // if we store everything, there is no error
                current_err = 0.0;
                break;
            }
        }
        self.error = Some(current_err);
        debug!(
            "Final Stored Data Length: {} Iterations: {}",
            self.data_points.len(),
            iterations
        );
    }

    pub fn compress_hinted(&mut self, data: &[f64], points: usize) {
        if self.max == self.min {
            debug!("Same max and min, we're done here!");
            return;
        }
        // The algorithm is simple, Select 10% of the data points, calculate the Polynomial based on those data points
        // Plus the max and min
        let data_len = data.len();
        // Instead of calculation, we use the provided count
        let point_count = points;
        // Step size
        let step = (data_len / point_count).max(1);
        // I can calculate the positions from here
        let mut points: Vec<f64> = (0..data_len).step_by(step).map(|f| f as f64).collect();
        // Pushing the last value if needed (and if data is not empty)
        if points.last() != Some(&(data_len as f64 - 1.)) {
            points.push(data_len as f64 - 1.);
        }
        // I need to extract the values for those points
        let values: Vec<f64> = points.iter().map(|&f| data[f as usize]).collect();

        debug!("Compressed Hinted Points: {points:?}");
        debug!("Compressed Hinted Values: {values:?}");

        self.data_points = values;
        // In-crate callers use at least max(3, len / 100) points on a frame of at
        // most MAX_FRAME_SAMPLES, so the step is at most 133. Fail loudly rather
        // than wrap to a step the decoder rejects or misreads.
        self.point_step = u8::try_from(step)
            .expect("point step must fit the BRO v1 payload; frame exceeds MAX_FRAME_SAMPLES");
    }

    pub fn compress(&mut self, data: &[f64]) {
        let points = if 3 >= (data.len() / 100) {
            3
        } else {
            data.len() / 100
        };
        self.compress_hinted(data, points)
    }

    pub fn decompress(data: &[u8]) -> Self {
        Self::try_decompress(data).expect("failed to decompress Polynomial payload")
    }

    pub fn try_decompress(data: &[u8]) -> Result<Self, DecodeError> {
        let polynomial: Self = decode_payload(data, "Polynomial payload")?;
        let codec = match &polynomial.id {
            PolynomialType::Polynomial => Compressor::Polynomial,
            PolynomialType::Idw => Compressor::Idw,
        };
        if !polynomial.min.is_finite() || !polynomial.max.is_finite() {
            return Err(DecodeError::InvalidFrame {
                codec,
                reason: "minimum and maximum values must be finite".to_string(),
            });
        }
        if polynomial
            .data_points
            .iter()
            .any(|value| !value.is_finite())
        {
            return Err(DecodeError::InvalidFrame {
                codec,
                reason: "data points must be finite".to_string(),
            });
        }
        if polynomial.point_step == 0 {
            return Err(DecodeError::InvalidFrame {
                codec,
                reason: "point_step must not be zero".to_string(),
            });
        }
        if polynomial.data_points.is_empty() && polynomial.min != polynomial.max {
            return Err(DecodeError::InvalidFrame {
                codec,
                reason: "data points must not be empty".to_string(),
            });
        }
        Ok(polynomial)
    }

    pub(crate) fn try_decompress_for_frame(
        data: &[u8],
        sample_count: usize,
        codec: Compressor,
    ) -> Result<Self, DecodeError> {
        let ((_polynomial_type, _bitdepth, encoded_point_count), _): (
            (PolynomialType, Bitdepth, u64),
            usize,
        ) = bincode::decode_from_slice(data, BinConfig::get_decode()).map_err(|source| {
            DecodeError::Bincode {
                context: "Polynomial payload",
                source,
            }
        })?;
        let point_count =
            checked_v1_point_count(encoded_point_count).map_err(|source| DecodeError::Bincode {
                context: "Polynomial payload",
                source,
            })?;
        if point_count > sample_count {
            return Err(DecodeError::InvalidFrame {
                codec,
                reason: format!(
                    "encoded {point_count} points exceed {sample_count} declared samples"
                ),
            });
        }
        Self::try_decompress(data)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let config = BinConfig::get();
        bincode::encode_to_vec(self, config).unwrap()
    }

    /// Since IDW and Polynomial are the same code everywhere, this function prepares the data
    /// to be used by one of the polynomial decompression methods
    fn get_positions(&self, frame_size: usize) -> Result<Vec<usize>, DecodeError> {
        let codec = match self.id {
            PolynomialType::Polynomial => Compressor::Polynomial,
            PolynomialType::Idw => Compressor::Idw,
        };
        if frame_size == 0 {
            return Err(DecodeError::InvalidFrame {
                codec,
                reason: "non-constant interpolation frame has zero samples".to_string(),
            });
        }
        let mut points = Vec::new();
        reserve_decode(
            &mut points,
            self.data_points.len(),
            "Polynomial/IDW positions",
        )?;
        for position_value in (0..frame_size).step_by(self.point_step as usize) {
            points.push(position_value);
        }
        // Always add the last position of the frame, if needed
        if points.last() != Some(&(frame_size - 1)) {
            points.push(frame_size - 1);
        }
        trace!("points {points:?}");
        Ok(points)
    }

    pub fn polynomial_to_data(&self, frame_size: usize) -> Vec<f64> {
        let mut decoder = Decoder::new();
        let mut output = Vec::with_capacity(frame_size);
        self.append_polynomial_to_data(frame_size, &mut decoder, &mut output)
            .expect("failed to allocate Polynomial output");
        output
    }

    // Thin LTO regresses this hot interpolation loop when it is inlined.
    #[inline(never)]
    fn append_polynomial_to_data(
        &self,
        frame_size: usize,
        _decoder: &mut Decoder,
        output: &mut Vec<f64>,
    ) -> Result<(), DecodeError> {
        // Create the interpolation
        let points = self.get_positions(frame_size)?;
        let mut key_vec = Vec::new();
        reserve_decode(&mut key_vec, points.len(), "Polynomial spline keys")?;
        for (current_key, (point, value)) in points.iter().zip(self.data_points.iter()).enumerate()
        {
            // CatmullRom needs at least 1 key behind and 2 ahead so this check.
            let interpolation = if current_key > 0 && points.len() - current_key > 2 {
                Interpolation::CatmullRom
            } else {
                Interpolation::Linear
            };
            key_vec.push(Key::new(*point as f64, *value, interpolation));
        }
        let spline = Spline::from_vec(key_vec);
        // Build the data
        // There is a problem with the spline calculation, that it might get a value for all positions. In those cases
        // we return the good value calculated. If that doesn't exist, we return the minimum value
        reserve_decode(output, frame_size, "Polynomial output")?;
        let mut prev = self.min;
        for value in 0..frame_size {
            let spline_value = spline.clamped_sample(value as f64).unwrap_or(prev);
            prev = spline_value;
            let reconstructed =
                round_and_limit_f64(spline_value, self.min, self.max, DECIMAL_PRECISION);
            if !reconstructed.is_finite() {
                return Err(DecodeError::InvalidFrame {
                    codec: Compressor::Polynomial,
                    reason: "interpolation produced a non-finite sample".to_string(),
                });
            }
            output.push(reconstructed);
        }
        Ok(())
    }

    pub fn idw_to_data(&self, frame_size: usize) -> Vec<f64> {
        let mut decoder = Decoder::new();
        let mut output = Vec::with_capacity(frame_size);
        self.append_idw_to_data(frame_size, &mut decoder, &mut output)
            .expect("failed to allocate IDW output");
        output
    }

    fn append_idw_to_data(
        &self,
        frame_size: usize,
        decoder: &mut Decoder,
        output: &mut Vec<f64>,
    ) -> Result<(), DecodeError> {
        let points = self.get_positions(frame_size)?;
        reserve_decode(output, frame_size, "IDW output")?;
        let weights = decoder.idw_scratch();
        weights.clear();
        reserve_decode(weights, points.len(), "IDW weights")?;
        for position in 0..frame_size {
            let interpolated =
                evaluate_idw_with_scratch(&points, &self.data_points, position, weights)?;
            let reconstructed =
                round_and_limit_f64(interpolated, self.min, self.max, DECIMAL_PRECISION);
            if !reconstructed.is_finite() {
                return Err(DecodeError::InvalidFrame {
                    codec: Compressor::Idw,
                    reason: "interpolation produced a non-finite sample".to_string(),
                });
            }
            output.push(reconstructed);
        }
        Ok(())
    }

    pub fn to_data(&self, frame_size: usize) -> Vec<f64> {
        let mut decoder = Decoder::new();
        let mut output = Vec::with_capacity(frame_size);
        self.append_to_data(frame_size, &mut decoder, &mut output)
            .expect("failed to allocate Polynomial/IDW output");
        output
    }

    pub(crate) fn append_to_data(
        &self,
        frame_size: usize,
        decoder: &mut Decoder,
        output: &mut Vec<f64>,
    ) -> Result<(), DecodeError> {
        if self.max == self.min {
            debug!("Same max and min, faster decompression!");
            let new_len = reserve_decode(output, frame_size, "Polynomial/IDW output")?;
            output.resize(new_len, self.max);
            return Ok(());
        }
        match self.id {
            PolynomialType::Idw => self.append_idw_to_data(frame_size, decoder, output),
            PolynomialType::Polynomial => {
                self.append_polynomial_to_data(frame_size, decoder, output)
            }
        }
    }
}

fn evaluate_idw_with_scratch(
    points: &[usize],
    values: &[f64],
    position: usize,
    weights: &mut Vec<f64>,
) -> Result<f64, DecodeError> {
    weights.clear();
    if let Ok(index) = points.binary_search(&position) {
        return Ok(values[index]);
    }

    let position = position as f64;
    let mut weight_sum = 0.0;
    weights.extend(points.iter().map(|point| {
        let distance = (position - *point as f64).abs();
        let weight = 1.0 / distance.powf(2.0);
        weight_sum += weight;
        weight
    }));
    Ok(weights
        .iter()
        .zip(values)
        .fold(0.0, |interpolated, (weight, value)| {
            interpolated + (weight / weight_sum) * value
        }))
}

pub fn polynomial(data: &[f64], p_type: PolynomialType) -> Vec<u8> {
    info!("Initializing Polynomial Compressor");
    let stats = DataStats::new(data);
    let mut c = Polynomial::new(data.len(), stats.min, stats.max, p_type, stats.bitdepth);
    c.compress(data);
    c.to_bytes()
}

pub fn polynomial_allowed_error(
    data: &[f64],
    allowed_error: f64,
    p_type: PolynomialType,
) -> CompressorResult {
    info!("Initializing Polynomial Compressor");
    let stats = DataStats::new(data);
    let mut c = Polynomial::new(data.len(), stats.min, stats.max, p_type, stats.bitdepth);
    c.compress_bounded(data, allowed_error);
    CompressorResult::new(c.to_bytes(), c.error.unwrap_or(0.0))
}

pub fn to_data(sample_number: usize, compressed_data: &[u8]) -> Vec<f64> {
    let c = Polynomial::decompress(compressed_data);
    c.to_data(sample_number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evaluate_idw_two_pass_reference(points: &[usize], values: &[f64], position: usize) -> f64 {
        if let Some(index) = points.iter().position(|point| *point == position) {
            return values[index];
        }

        let position = position as f64;
        let weight_sum = points.iter().fold(0.0, |sum, point| {
            let distance = (position - *point as f64).abs();
            sum + 1.0 / distance.powf(2.0)
        });
        points
            .iter()
            .zip(values)
            .fold(0.0, |interpolated, (point, value)| {
                let distance = (position - *point as f64).abs();
                let weight = 1.0 / distance.powf(2.0);
                interpolated + (weight / weight_sum) * value
            })
    }

    #[test]
    fn idw_reusable_weights_match_two_pass_reference_bit_exactly() {
        let points = [0, 4, 9, 15, 22];
        let values = [1.25, -3.5, 8.0, 0.125, 13.75];
        let positions = [0, 1, 4, 2, 9, 3, 5, 7, 15, 11, 14, 18, 22, 21];
        let mut weights = Vec::with_capacity(points.len());

        for position in positions {
            let expected = evaluate_idw_two_pass_reference(&points, &values, position);
            let actual = evaluate_idw_with_scratch(&points, &values, position, &mut weights)
                .expect("IDW weight scratch allocation must succeed");
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "position {position} changed IDW evaluation bits"
            );
        }
    }

    #[test]
    fn test_polynomial_u8() {
        let vector1 = vec![1.0, 0.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Polynomial),
            [
                0, 3, 4, 1, 2, 3, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 64, 4
            ]
        );
    }

    #[test]
    fn test_polynomial_i16() {
        let vector1 = vec![1.0, 0.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 500.0];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Polynomial),
            [
                0, 2, 4, 2, 4, 6, 251, 232, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 64, 127, 64,
                4
            ]
        );
    }

    #[test]
    fn test_polynomial_i32() {
        let vector1 = vec![
            40001.0, 40000.0, 40001.0, 40001.0, 40002.0, 40001.0, 40001.0, 40001.0, 40003.0,
            40001.0, 40001.0, 40005.0,
        ];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Polynomial),
            [
                0, 1, 4, 252, 130, 56, 1, 0, 252, 132, 56, 1, 0, 252, 134, 56, 1, 0, 252, 138, 56,
                1, 0, 0, 0, 0, 0, 0, 136, 227, 64, 0, 0, 0, 0, 160, 136, 227, 64, 4
            ]
        );
    }

    #[test]
    fn test_polynomial_f64() {
        let vector1 = vec![1.1, 0.1, 1.1, 1.1, 2.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Polynomial),
            [
                0, 0, 4, 154, 153, 153, 153, 153, 153, 241, 63, 0, 0, 0, 0, 0, 0, 0, 64, 0, 0, 0,
                0, 0, 0, 8, 64, 0, 0, 0, 0, 0, 0, 20, 64, 154, 153, 153, 153, 153, 153, 185, 63, 0,
                0, 0, 0, 0, 0, 20, 64, 4
            ]
        );
    }

    #[test]
    fn test_polynomial_compression() {
        let vector1 = vec![
            1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 5.0, 1.0, 2.0, 7.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0,
        ];
        let frame_size = vector1.len();
        let idw_data = polynomial(&vector1, PolynomialType::Polynomial);
        let out = Polynomial::decompress(&idw_data).to_data(frame_size);
        assert_eq!(
            out,
            [
                1.0, 1.4, 1.8, 2.2, 2.6, 3.0, 2.824, 2.392, 1.848, 1.336, 1.0, 1.0, 1.0, 1.0, 1.0,
                1.0, 5.0
            ]
        );
    }

    #[test]
    fn test_polynomial_linear_compression() {
        let vector1 = vec![
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0,
        ];
        let frame_size = vector1.len();
        let idw_data = polynomial(&vector1, PolynomialType::Polynomial);
        let out = Polynomial::decompress(&idw_data).to_data(frame_size);
        assert_eq!(
            out,
            [
                1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0
            ]
        );
    }

    #[test]
    fn test_to_allowed_error() {
        let vector1 = vec![
            1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 5.0, 1.0, 2.0, 7.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0,
        ];
        let frame_size = vector1.len();
        let cr = polynomial_allowed_error(&vector1, 0.05, PolynomialType::Polynomial);
        let out = Polynomial::decompress(&cr.compressed_data).to_data(frame_size);
        let e = calculate_error(&vector1, &out);
        assert!(e <= 0.05);
    }

    #[test]
    fn test_idw() {
        let vector1 = vec![1.0, 0.0, 1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Idw),
            [
                1, 3, 4, 1, 2, 3, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 64, 4
            ]
        );
    }

    #[test]
    fn test_idw_compression() {
        let vector1 = vec![
            1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 5.0, 1.0, 2.0, 7.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0,
        ];
        let frame_size = vector1.len();
        let idw_data = polynomial(&vector1, PolynomialType::Idw);
        let out = Polynomial::decompress(&idw_data).to_data(frame_size);
        assert_eq!(
            out,
            [
                1.0, 1.13167, 1.62573, 2.32782, 2.83429, 3.0, 2.8335, 2.34163, 1.68979, 1.184, 1.0,
                1.18933, 1.64488, 1.9634, 1.77047, 1.0, 5.0
            ]
        );
    }

    #[test]
    fn test_idw_linear_compression() {
        let vector1 = vec![
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0,
        ];
        let frame_size = vector1.len();
        let idw_data = polynomial(&vector1, PolynomialType::Idw);
        let out = Polynomial::decompress(&idw_data).to_data(frame_size);
        assert_eq!(
            out,
            [
                1.0, 1.62873, 3.51429, 4.84995, 5.0, 5.40622, 7.05871, 8.64807, 9.0, 9.37719,
                11.18119, 12.0
            ]
        );
    }

    #[test]
    fn test_idw_to_allowed_error() {
        let vector1 = vec![
            1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 5.0, 1.0, 2.0, 7.0, 1.0, 1.0, 1.0, 3.0, 1.0, 1.0, 5.0,
        ];
        let frame_size = vector1.len();
        let cr = polynomial_allowed_error(&vector1, 0.02, PolynomialType::Idw);
        let out = Polynomial::decompress(&cr.compressed_data).to_data(frame_size);
        let e = calculate_error(&vector1, &out);
        assert!(e <= 0.02);
    }

    #[test]
    fn test_line_polynomial() {
        let vector1 = vec![1.0, 1.0, 1.0, 1.0];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Polynomial),
            [
                0, 3, 0, 0, 0, 0, 0, 0, 0, 240, 63, 0, 0, 0, 0, 0, 0, 240, 63, 1
            ]
        );
    }

    #[test]
    fn test_line_idw() {
        let vector1 = vec![1.0, 1.0, 1.0, 1.0];
        assert_eq!(
            polynomial(&vector1, PolynomialType::Idw),
            [
                1, 3, 0, 0, 0, 0, 0, 0, 0, 240, 63, 0, 0, 0, 0, 0, 0, 240, 63, 1
            ]
        );
    }

    fn store_everything(data_len: usize, ptype: PolynomialType) -> Polynomial {
        let data: Vec<f64> = (0..data_len).map(|i| (i % 97) as f64).collect();
        let mut poly = Polynomial::new(data_len, 0.0, 96.0, ptype, Bitdepth::F64);
        poly.compress_hinted(&data, data_len);
        poly
    }

    #[test]
    fn store_everything_at_the_frame_maximum_hits_but_does_not_pass_the_v1_point_maximum() {
        for ptype in [PolynomialType::Polynomial, PolynomialType::Idw] {
            for data_len in [3, 399, 400, MAX_V1_POINT_COUNT - 1, MAX_V1_POINT_COUNT] {
                let poly = store_everything(data_len, ptype.clone());
                assert_eq!(poly.data_points.len(), data_len, "{ptype:?} {data_len}");
                assert_eq!(poly.point_step, 1);
                // The payload parses with the decoder's own point limit.
                let parsed = Polynomial::try_decompress(&poly.to_bytes())
                    .unwrap_or_else(|error| panic!("{ptype:?} {data_len}: {error}"));
                assert_eq!(parsed.data_points.len(), data_len);
            }
            assert_eq!(MAX_V1_POINT_COUNT, crate::error::MAX_FRAME_SAMPLES);
        }
    }

    #[test]
    fn default_point_selection_keeps_the_step_in_a_u8_for_every_frame_size() {
        for data_len in [1, 2, 3, 4, 255, 256, 299, 300, 399, 400, 499, 512, 131_072] {
            let data: Vec<f64> = (0..data_len).map(|i| (i % 97) as f64).collect();
            let mut poly = Polynomial::new(
                data_len,
                0.0,
                96.0,
                PolynomialType::Polynomial,
                Bitdepth::F64,
            );
            poly.compress(&data);
            assert!(poly.point_step >= 1, "{data_len}");
            assert!(poly.data_points.len() <= MAX_V1_POINT_COUNT, "{data_len}");
        }
    }

    #[test]
    #[should_panic(expected = "point step must fit")]
    fn a_step_that_does_not_fit_a_u8_is_never_truncated() {
        // Direct callers that ask for too few points get a loud failure, not a
        // wrapped step the decoder would reject or misread.
        let data: Vec<f64> = (0..1000).map(|i| (i % 97) as f64).collect();
        let mut poly = Polynomial::new(1000, 0.0, 96.0, PolynomialType::Idw, Bitdepth::F64);
        poly.compress_hinted(&data, 2);
    }
}
