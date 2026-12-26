#![cfg_attr(not(feature = "std"), no_std)]

use zerocopy::{FromBytes, Immutable, IntoBytes, TryFromBytes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrayView<'a, T> {
    pub buf: &'a [T],
    pub shape: &'a [usize],
}

impl<'a, T> ArrayView<'a, T> {
    pub fn from_bytes_shape_unchecked(buf: &'a [u8], shape: &'a [usize]) -> Option<Self>
    where
        [T]: TryFromBytes + Immutable,
    {
        let count = shape
            .iter()
            .try_fold(1usize, |acc, &d| acc.checked_mul(d))?;
        let buf = <[T]>::try_ref_from_bytes_with_elems(buf, count).ok()?;
        Some(ArrayView { buf, shape })
    }

    pub fn from_buf_shape_unchecked(buf: &'a [T], shape: &'a [usize]) -> Self {
        ArrayView { buf, shape }
    }

    pub fn as_bytes(&self) -> &[u8] {
        // Safe because we're only reading the bytes and T is guaranteed to be properly aligned
        unsafe {
            core::slice::from_raw_parts(
                self.buf.as_ptr() as *const u8,
                core::mem::size_of_val(self.buf),
            )
        }
    }

    pub fn shape(&self) -> &[usize] {
        self.shape
    }

    pub fn buf(&self) -> &[T] {
        self.buf
    }

    pub fn len(&self) -> usize {
        self.shape
            .iter()
            .copied()
            .fold(1usize, usize::saturating_mul)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ArrayViewMut<'a, T> {
    pub buf: &'a mut [T],
    pub shape: &'a [usize],
}

impl<'a, T> ArrayViewMut<'a, T> {
    pub fn from_bytes_shape_unchecked(buf: &'a mut [u8], shape: &'a [usize]) -> Option<Self>
    where
        [T]: TryFromBytes + IntoBytes,
    {
        let count = shape
            .iter()
            .try_fold(1usize, |acc, &d| acc.checked_mul(d))?;
        let buf = <[T]>::try_mut_from_bytes_with_elems(buf, count).ok()?;
        Some(ArrayViewMut { buf, shape })
    }

    pub fn from_buf_shape_unchecked(buf: &'a mut [T], shape: &'a [usize]) -> Self {
        ArrayViewMut { buf, shape }
    }

    pub fn as_view(&self) -> ArrayView<'_, T> {
        ArrayView {
            buf: self.buf,
            shape: self.shape,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        // Safe because we're only reading the bytes and T is guaranteed to be properly aligned
        unsafe {
            core::slice::from_raw_parts(
                self.buf.as_ptr() as *const u8,
                core::mem::size_of_val(self.buf),
            )
        }
    }

    pub fn as_bytes_mut(&mut self) -> &mut [u8]
    where
        [T]: FromBytes + IntoBytes,
    {
        self.buf.as_mut_bytes()
    }

    pub fn shape(&self) -> &[usize] {
        self.shape
    }

    pub fn buf(&self) -> &[T] {
        self.buf
    }

    pub fn buf_mut(&mut self) -> &mut [T] {
        self.buf
    }

    pub fn len(&self) -> usize {
        self.shape
            .iter()
            .copied()
            .fold(1usize, usize::saturating_mul)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(feature = "std")]
use std::fmt;

#[cfg(feature = "std")]
impl<T: fmt::Display> fmt::Display for ArrayViewMut<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_view().fmt(f)
    }
}

#[cfg(feature = "std")]
impl<T: fmt::Display> fmt::Display for ArrayView<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Constants from ndarray for consistency
        const MANY_ELEM_LIMIT: usize = 500;
        const AXIS_LIMIT: usize = 6;
        const ROW_LIMIT: usize = 11;
        const COL_LIMIT: usize = 11;

        let no_limit = f.alternate() || self.len() < MANY_ELEM_LIMIT;

        // Helper function to format array slice
        fn write_element<T: fmt::Display>(
            f: &mut fmt::Formatter<'_>,
            x: &T,
            precision: Option<usize>,
        ) -> fmt::Result {
            if let Some(prec) = precision {
                write!(f, "{:.prec$}", x, prec = prec)
            } else {
                write!(f, "{}", x)
            }
        }

        fn format_slice<T: fmt::Display>(
            slice: &[T],
            f: &mut fmt::Formatter<'_>,
            limit: usize,
            precision: Option<usize>,
        ) -> fmt::Result {
            if slice.is_empty() {
                return Ok(());
            }

            let show_all = limit == usize::MAX;
            let edge = limit / 2;

            if show_all || slice.len() <= limit {
                // Show all elements
                write_element(f, &slice[0], precision)?;
                for x in slice.iter().skip(1) {
                    write!(f, ", ")?;
                    write_element(f, x, precision)?;
                }
            } else {
                // Show edges with ellipsis
                write_element(f, &slice[0], precision)?;
                for x in slice.iter().take(edge).skip(1) {
                    write!(f, ", ")?;
                    write_element(f, x, precision)?;
                }

                write!(f, ", ...")?;
                for x in slice.iter().skip(slice.len() - edge) {
                    write!(f, ", ")?;
                    write_element(f, x, precision)?;
                }
            }
            Ok(())
        }

        if self.is_empty() || self.buf.is_empty() {
            write!(
                f,
                "{}{}",
                "[".repeat(self.shape.len()),
                "]".repeat(self.shape.len())
            )?;
            return Ok(());
        }

        // Special case for 0-dimensional array (scalar)
        let precision = f.precision();
        if self.shape.is_empty() {
            return write_element(f, &self.buf[0], precision);
        }

        // Helper function to recursively format n-dimensional arrays
        fn format_recursive<T: fmt::Display>(
            view: &ArrayView<T>,
            f: &mut fmt::Formatter<'_>,
            depth: usize,
            no_limit: bool,
            precision: Option<usize>,
        ) -> fmt::Result {
            let limit = if no_limit {
                usize::MAX
            } else if depth == 0 {
                ROW_LIMIT
            } else if depth == 1 {
                COL_LIMIT
            } else {
                AXIS_LIMIT
            };

            if view.shape.len() == 1 {
                write!(f, "[")?;
                format_slice(view.buf, f, limit, precision)?;
                write!(f, "]")?;
                return Ok(());
            }

            let len = view.shape[0];
            let sub_len: usize = view.shape[1..]
                .iter()
                .copied()
                .fold(1usize, usize::saturating_mul);
            if sub_len == 0 {
                write!(f, "[]")?;
                return Ok(());
            }

            write!(f, "[")?;

            if len <= limit || no_limit {
                // Show all subarrays
                if let Some(first) = view.buf.chunks(sub_len).next() {
                    let subview = ArrayView {
                        buf: first,
                        shape: &view.shape[1..],
                    };
                    format_recursive(&subview, f, depth + 1, no_limit, precision)?;
                }
                for chunk in view.buf.chunks(sub_len).skip(1) {
                    write!(f, ",\n{}", " ".repeat(depth + 1))?;
                    let subview = ArrayView {
                        buf: chunk,
                        shape: &view.shape[1..],
                    };
                    format_recursive(&subview, f, depth + 1, no_limit, precision)?;
                }
            } else {
                // Show edges with ellipsis
                let edge = limit / 2;

                // First edge
                for (i, chunk) in view.buf.chunks(sub_len).take(edge).enumerate() {
                    if i > 0 {
                        write!(f, ",\n{}", " ".repeat(depth + 1))?;
                    }
                    let subview = ArrayView {
                        buf: chunk,
                        shape: &view.shape[1..],
                    };
                    format_recursive(&subview, f, depth + 1, no_limit, precision)?;
                }

                // Ellipsis
                write!(f, ",\n{}", " ".repeat(depth + 1))?;
                write!(f, "...")?;

                // Last edge
                for chunk in view.buf.chunks(sub_len).skip(len - edge) {
                    write!(f, ",\n{}", " ".repeat(depth + 1))?;
                    let subview = ArrayView {
                        buf: chunk,
                        shape: &view.shape[1..],
                    };
                    format_recursive(&subview, f, depth + 1, no_limit, precision)?;
                }
            }

            write!(f, "]")?;
            Ok(())
        }

        format_recursive(self, f, 0, no_limit, precision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_array_view_mut() {
        let mut data = [1.0f64, 2.0, 3.0, 4.0];
        let shape = [2, 2];
        let mut view = ArrayViewMut::from_buf_shape_unchecked(&mut data, &shape);
        assert_eq!(view.len(), 4);
        view.buf_mut()[1] = 20.0;
        assert_eq!(view.as_view().buf(), &[1.0, 20.0, 3.0, 4.0]);
    }

    #[cfg(feature = "std")]
    #[test]
    fn test_display_truncation() {
        let data: std::vec::Vec<usize> = (0..600).collect();
        let shape = [600];
        let view = ArrayView::from_buf_shape_unchecked(&data, &shape);
        let s = std::format!("{view}");
        assert_eq!(s, "[0, 1, 2, 3, 4, ..., 595, 596, 597, 598, 599]");
    }
}

#[cfg(kani)]
mod verify {
    use super::*;

    #[kani::proof]
    #[kani::unwind(10)]
    fn from_bytes_shape_unchecked_no_panic() {
        let mut raw: [u8; 32] = kani::any();
        let byte_len: usize = kani::any();
        kani::assume(byte_len <= raw.len());

        // Symbolic 0D, 1D, and 2D shapes (bounded for fast SAT + explicit overflow cases below)
        let d0: usize = kani::any();
        let d1: usize = kani::any();
        kani::assume(d0 <= 16 && d1 <= 16);
        let dims = [d0, d1];
        let rank: usize = kani::any();
        kani::assume(rank <= 2);
        let shape = &dims[..rank];

        if let Some(view) = ArrayView::<f64>::from_bytes_shape_unchecked(&raw[..byte_len], shape) {
            let expected = shape
                .iter()
                .try_fold(1usize, |acc, &d| acc.checked_mul(d))
                .expect("accepted shape must not overflow");
            assert_eq!(view.buf().len(), expected);
            assert_eq!(view.len(), expected);
            assert_eq!(view.is_empty(), expected == 0);
            assert_eq!(view.shape().len(), rank);
            assert_eq!(
                view.as_bytes().len(),
                expected * core::mem::size_of::<f64>()
            );
        }

        if let Some(mut view_mut) =
            ArrayViewMut::<f64>::from_bytes_shape_unchecked(&mut raw[..byte_len], shape)
        {
            let expected = shape
                .iter()
                .try_fold(1usize, |acc, &d| acc.checked_mul(d))
                .expect("accepted shape must not overflow");
            assert_eq!(view_mut.buf().len(), expected);
            assert_eq!(view_mut.len(), expected);
            assert_eq!(view_mut.is_empty(), expected == 0);
            assert_eq!(view_mut.shape().len(), rank);
            assert_eq!(
                view_mut.as_bytes().len(),
                expected * core::mem::size_of::<f64>()
            );
            assert_eq!(
                view_mut.as_bytes_mut().len(),
                expected * core::mem::size_of::<f64>()
            );
        }

        // Explicit overflowing 2D and 3D shapes must return None, never panic
        assert!(ArrayView::<f64>::from_bytes_shape_unchecked(&raw, &[usize::MAX, 2]).is_none());
        assert!(
            ArrayView::<f64>::from_bytes_shape_unchecked(&raw, &[1 << 40, 1 << 40, 0]).is_none()
        );
        assert!(
            ArrayViewMut::<f64>::from_bytes_shape_unchecked(&mut raw, &[usize::MAX, 2]).is_none()
        );
        assert!(
            ArrayViewMut::<f64>::from_bytes_shape_unchecked(&mut raw, &[1 << 40, 1 << 40, 0])
                .is_none()
        );
    }

    #[kani::proof]
    #[kani::unwind(6)]
    fn array_view_len_no_panic() {
        let buf: [u32; 4] = kani::any();
        let d0: usize = kani::any();
        let d1: usize = kani::any();
        let dims = [d0, d1];
        let rank: usize = kani::any();
        kani::assume(rank <= 2);
        let shape = &dims[..rank];

        let view = ArrayView::from_buf_shape_unchecked(&buf, shape);
        let len = view.len();
        assert_eq!(view.is_empty(), len == 0);

        let mut buf_mut = buf;
        let view_mut = ArrayViewMut::from_buf_shape_unchecked(&mut buf_mut, shape);
        assert_eq!(view_mut.len(), len);
        assert_eq!(view_mut.is_empty(), len == 0);

        // Explicit 3D overflow check
        let ov = ArrayView::from_buf_shape_unchecked(&buf, &[usize::MAX, 2, 3]);
        assert_eq!(ov.len(), usize::MAX);
        assert!(!ov.is_empty());
    }
}
