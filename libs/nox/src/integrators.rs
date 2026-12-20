//! ODE integrators.
use core::ops::{Add, Mul};

use crate::Field;

pub fn rk4<DT, U, DU, F>(dt: DT, state: &U, func: F) -> U
where
    DT: Field + for<'a> Mul<&'a DU, Output = DU>,
    F: for<'a> Fn(&'a U) -> DU,
    for<'a> &'a U: Add<DU, Output = U>,
    DU: Add<DU, Output = DU>,
{
    let two = DT::TWO;
    let k1: DU = func(state);
    let k2 = func(&(state + (dt / two) * &k1));
    let k3 = func(&(state + (dt / two) * &k2));
    let k4 = func(&(state + dt * &k3));

    state + (dt / DT::SIX) * &(k1 + (two * &k2) + two * &k3 + k4)
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;

    use crate::{Vector, array};

    use super::*;

    #[test]
    fn test_rk4_simple() {
        let func = |u: &Vector<f64, 2>| {
            let [_x, v] = u.parts();
            Vector::from_arr([v, 0.0])
        };
        let state = Vector::<f64, 2>::from([0.0, 2.0]);

        let result = rk4(0.1, &state, func);
        assert_eq!(result, array![0.2, 2.0]);

        let func = |u: &Vector<f64, 2>| {
            let [_x, v] = u.parts();
            Vector::from_arr([v, 1.0])
        };
        let mut state = Vector::<f64, 2>::from([0.0, 2.0]);

        for _ in 0..10 {
            state = rk4(0.1, &state, func);
        }
        assert_relative_eq!(state, array![2.5, 3.0], epsilon = 1e-6);
    }
}
