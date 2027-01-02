//! Calls each of the programs, as a crate that links them does.

use metor_lang_example::programs::{control, frames, kinds, prelude};
use metor_lang_example::{Imu, Mode};
use metor_lang_std::{Context, Optional, Trap};

const STACK: usize = 64 * 1024;

#[test]
fn a_controller_runs() -> Result<(), Trap> {
    let cx = Context::new(STACK);
    let start = control::Detumble_init_defaults(&cx)?.start;
    let mut state = control::Detumble_init(&cx, 2.0, &start)?;
    let limit = control::detumble_defaults(&cx)?.limit;
    let mut imu = Imu {
        time: 0,
        rate: [0.4, -0.2, 8.0],
        good: true,
    };
    let none = control::detumble(&cx, &mut state, &imu, None, limit)?;
    assert!(none.is_none());
    let torque = control::detumble(&cx, &mut state, &imu, Some(&Mode::Detumble), limit)?;
    let frames::Torque { value } = torque.expect("the rate is good");
    assert_eq!(value, [-0.2, 0.1, -1.0]);
    assert_eq!(state.rates.items[0], imu.rate);
    imu.good = false;
    let none = control::detumble(&cx, &mut state, &imu, Some(&Mode::Detumble), limit)?;
    assert!(none.is_none());
    Ok(())
}

#[test]
fn every_kind_of_value_crosses() -> Result<(), Trap> {
    let cx = Context::new(STACK);
    let radius = 1.5;
    let all = kinds::Everything {
        shape: kinds::CircleOrSquare::Circle(kinds::Circle { radius }),
        maybe: Some(kinds::Circle { radius }).into(),
        pair: prelude::Tuple2(7, -8),
        modes: [Mode::Idle, Mode::Detumble],
        tagged: kinds::Tagged {
            r#type: 3,
            unused_types: std::marker::PhantomData,
        },
        grid: [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
    };
    let turned = kinds::turn(&cx, &all)?;
    let kinds::CircleOrSquare::Square(square) = turned.shape else {
        panic!("{turned:?}");
    };
    assert_eq!(square.side, 1.5);
    assert!(matches!(turned.maybe, Optional::None));
    assert_eq!(turned.pair, prelude::Tuple2(8, 8));
    assert_eq!(turned.modes, [Mode::Detumble, Mode::Idle]);
    assert_eq!(turned.tagged.r#type, 3);
    assert_eq!(turned.grid, [[2.0, 4.0, 6.0], [8.0, 10.0, 12.0]]);
    let again = kinds::turn(&cx, &turned)?;
    assert!(matches!(again.shape, kinds::CircleOrSquare::Circle(circle) if circle.radius == 1.5));
    assert!(matches!(again.maybe, Optional::Some(circle) if circle.radius == 9.0));

    assert_eq!(kinds::greet(&cx, "crew", 12)?.to_string(), "crew 12");
    assert_eq!(kinds::greet(&cx, "", 1)?.to_string(), " 1");
    let circles = [kinds::Circle { radius }; 3];
    let total = kinds::total(&cx, &[1.0, 2.0], &circles, 10)?;
    assert_eq!(total, prelude::Tuple2(7.5, 15));
    assert_eq!(kinds::total(&cx, &[], &[], 0)?, prelude::Tuple2(0.0, 0));

    let mut list = prelude::FixedList::<kinds::Circle, 2>::empty();
    let one = circles[0];
    assert!(kinds::append(&cx, &mut list, &Optional::None, Some(&one))?);
    assert!(!kinds::append(
        &cx,
        &mut list,
        &Some(one).into(),
        Some(&one)
    )?);

    let mut flag = false;
    let empty = kinds::Empty {};
    assert_eq!(
        kinds::other(&cx, Mode::Idle, &mut flag, &empty)?,
        Mode::Detumble
    );
    assert!(flag);
    let defaults = kinds::match__defaults(&cx)?;
    assert_eq!(
        (defaults.r#loop, defaults.name.to_string()),
        (7, "abc".into())
    );
    kinds::match_(&cx, defaults.r#loop, &defaults.name)
}

#[test]
fn a_stopped_call_is_an_error() {
    let cx = Context::new(STACK);
    assert_eq!(kinds::divide(&cx, -7, 2), Ok(-4));
    assert_eq!(kinds::divide(&cx, 1, 0), Err(Trap::DividedByZero));
    let too_long = kinds::greet(&Context::new(0), "crew", 12);
    assert_eq!(too_long.map(|_| ()), Err(Trap::StackOverflow));
}
