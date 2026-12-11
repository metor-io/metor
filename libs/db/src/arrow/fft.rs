use std::any::Any;
use std::sync::Arc;

use arrow::array::{Array, Float64Array, TimestampMicrosecondArray};
use arrow::datatypes::DataType;
use arrow_schema::TimeUnit;
use datafusion::common::Result as DataFusionResult;
use datafusion::logical_expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use rustfft::{FftPlanner, num_complex::Complex};

#[derive(Debug)]
pub struct FrequencyDomainUDF {
    signature: Signature,
}

impl FrequencyDomainUDF {
    pub fn new() -> Self {
        Self {
            signature: Signature::exact(
                vec![DataType::Timestamp(TimeUnit::Microsecond, None)],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for FrequencyDomainUDF {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn name(&self) -> &str {
        "fftfreq"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DataFusionResult<DataType> {
        Ok(DataType::Float64)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> DataFusionResult<ColumnarValue> {
        let input = match &args.args[0] {
            ColumnarValue::Array(array) => array.clone(),
            ColumnarValue::Scalar(_scalar) => {
                return Err(datafusion::error::DataFusionError::Internal(
                    "frequency_domain function expects array input".to_string(),
                ));
            }
        };

        let input = input
            .as_any()
            .downcast_ref::<TimestampMicrosecondArray>()
            .ok_or_else(|| {
                datafusion::error::DataFusionError::Internal(
                    "Expected TimestampMicrosecondArray input".to_string(),
                )
            })?;
        let n = input.len();
        if n == 0 {
            return Ok(ColumnarValue::Array(Arc::new(Float64Array::new_null(0))));
        }

        let frequencies = compute_fft_frequencies(input.values());
        Ok(ColumnarValue::Array(Arc::new(frequencies)))
    }
}

fn compute_fft_frequencies(timestamps_us: &[i64]) -> Float64Array {
    let n = timestamps_us.len();
    if n <= 1 {
        return Float64Array::from(vec![0.0; n]);
    }
    let (count, sum) = timestamps_us
        .windows(2)
        .map(|window| (window[1] as f64 - window[0] as f64) * 1e-6)
        .fold((0usize, 0.0), |(count, sum), x| (count + 1, sum + x));
    let period = sum / count as f64;
    if !period.is_finite() || period <= 0.0 {
        return Float64Array::from(vec![0.0; n]);
    }

    // Matches `compute_fft_magnitudes`'s `rotate_right(n / 2)` (centered
    // fftshift): bin `i` corresponds to signed index `i - (n / 2)`.
    let sample_rate = 1.0 / period;
    let shift = (n / 2) as isize;
    (0..n)
        .map(|i| ((i as isize - shift) as f64) * sample_rate / n as f64)
        .collect()
}

#[derive(Debug)]
pub struct FftUDF {
    signature: Signature,
}

impl FftUDF {
    pub fn new() -> Self {
        Self {
            signature: Signature::exact(vec![DataType::Float64], Volatility::Immutable),
        }
    }
}

impl ScalarUDFImpl for FftUDF {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn name(&self) -> &str {
        "fft"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> DataFusionResult<DataType> {
        Ok(DataType::Float64)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> DataFusionResult<ColumnarValue> {
        let input = match &args.args[0] {
            ColumnarValue::Array(array) => array.clone(),
            ColumnarValue::Scalar(_scalar) => {
                return Err(datafusion::error::DataFusionError::Internal(
                    "fft_magnitudes function expects array input".to_string(),
                ));
            }
        };

        let input = input
            .as_any()
            .downcast_ref::<Float64Array>()
            .ok_or_else(|| {
                datafusion::error::DataFusionError::Internal(
                    "Expected Float64Array input".to_string(),
                )
            })?;

        let array = compute_fft_magnitudes(input.values());
        Ok(ColumnarValue::Array(Arc::new(array)))
    }
}

fn compute_fft_magnitudes(input: &[f64]) -> Float64Array {
    if input.is_empty() {
        return Float64Array::from(vec![0f64; 0]);
    }

    let mut buffer: Vec<Complex<f64>> = input.iter().map(|&x| Complex::new(x, 0.0)).collect();

    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft_forward(input.len());
    fft.process(&mut buffer);

    let mut mags: Vec<_> = buffer.iter().map(|c| c.norm()).collect();
    let shift = mags.len() / 2;
    mags.rotate_right(shift);
    Float64Array::from(mags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_frequencies_match_centered_fftshift() {
        // 1 Hz sampling (1_000_000 µs step).
        let even = compute_fft_frequencies(&[0, 1_000_000, 2_000_000, 3_000_000]);
        assert_eq!(even.values(), &[-0.5, -0.25, 0.0, 0.25]);

        let odd = compute_fft_frequencies(&[0, 1_000_000, 2_000_000, 3_000_000, 4_000_000]);
        assert_eq!(odd.values(), &[-0.4, -0.2, 0.0, 0.2, 0.4]);

        // Edge cases do not produce NaN/Inf.
        assert_eq!(compute_fft_frequencies(&[42]).values(), &[0.0]);
        assert_eq!(
            compute_fft_frequencies(&[10, 10, 10]).values(),
            &[0.0, 0.0, 0.0]
        );
    }
}
