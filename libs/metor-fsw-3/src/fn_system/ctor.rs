//! The [`Ctor`] trait, which lets a plain fn build a system's state.

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;

use crate::coordinator::{MakeError, Params};
use crate::def::Records;
use crate::io::{Io, IoInit};
use crate::system::SystemDef;

/// What a ctor may read about the instance it builds.
#[derive(Clone, Copy, Debug)]
pub struct Bound<'a> {
    /// The instance's ports, as bound.
    pub def: &'a SystemDef,
    /// Every record the system table knows about.
    pub records: &'a Records,
}

/// Builds a system's state from its config params.
///
/// It is implemented for fns that take no params, fns that take a
/// deserializable params type, and fns that take params and may fail with a
/// [`MakeError`]. A fn that allocates IO buffers takes a trailing
/// `&mut IoInit` and may fail. A fn that reads its bound ports takes a
/// trailing `&Bound` and may fail. `Marker` keeps these impls from
/// overlapping.
pub trait Ctor<S, Marker> {
    /// Builds the state.
    ///
    /// Decodes `params` first if the constructor takes them.
    fn make(
        &self,
        params: Params<'_>,
        io: &mut IoInit<'_>,
        bound: &Bound<'_>,
    ) -> Result<S, MakeError>;

    /// Returns the JSON Schema of the params type.
    ///
    /// Returns `None` if the constructor takes no params.
    fn schema() -> Option<Box<RawValue>> {
        None
    }

    /// Builds the state of system `id` with an `IoInit` over `io`'s arena,
    /// or one that refuses every allocation when the system has no queue.
    fn make_with_io(
        &self,
        id: &str,
        params: Params<'_>,
        io: Option<&Io>,
        bound: &Bound<'_>,
    ) -> Result<S, MakeError> {
        let mut init = io.map_or_else(|| IoInit::empty(id), |io| IoInit::new(io.arena(), id));
        let state = self.make(params, &mut init, bound)?;
        init.finish();
        Ok(state)
    }
}

#[cfg(test)]
impl Bound<'static> {
    /// A bound with no ports and no records.
    pub(crate) fn empty() -> Self {
        static DEF: std::sync::LazyLock<SystemDef> = std::sync::LazyLock::new(|| SystemDef {
            name: "".into(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            log: None,
            grants: Vec::new(),
            io: None,
        });
        static RECORDS: std::sync::LazyLock<Records> = std::sync::LazyLock::new(Records::default);
        Self {
            def: &DEF,
            records: &RECORDS,
        }
    }
}

/// Marks the constructor forms that take an `&mut IoInit`.
#[derive(Debug)]
pub struct WithIo;

fn schema_of<P: JsonSchema>() -> Option<Box<RawValue>> {
    serde_json::value::to_raw_value(&schemars::schema_for!(P)).ok()
}

/// Marks the constructor form that takes the instance's [`Bound`] ports.
#[derive(Debug)]
pub struct WithDef;

macro_rules! impl_ctor {
    (no_params $marker:ty, Fn($($arg:ty),*) -> $ret:ty, |$f:ident, $io:ident| $body:expr) => {
        impl<S, F: Fn($($arg),*) -> $ret> Ctor<S, $marker> for F {
            fn make(&self, _: Params<'_>, $io: &mut IoInit<'_>, _: &Bound<'_>) -> Result<S, MakeError> {
                let $f = self;
                $body
            }
        }
    };
    (params $marker:ty, Fn($($arg:ty),*) -> $ret:ty, |$f:ident, $p:ident, $io:ident, $b:ident| $body:expr) => {
        impl<S, P: DeserializeOwned + JsonSchema, F: Fn($($arg),*) -> $ret> Ctor<S, $marker> for F {
            fn make(&self, params: Params<'_>, $io: &mut IoInit<'_>, $b: &Bound<'_>) -> Result<S, MakeError> {
                let ($f, $p) = (self, params.decode()?);
                $body
            }

            fn schema() -> Option<Box<RawValue>> {
                schema_of::<P>()
            }
        }
    };
}

impl_ctor!(no_params (), Fn() -> S, |f, _io| Ok(f()));
impl_ctor!(
    no_params(WithIo,),
    Fn(&mut IoInit<'_>) -> Result<S, MakeError>,
    |f, io| f(io)
);
impl_ctor!(params (P,), Fn(P) -> S, |f, p, _io, _b| Ok(f(p)));
impl_ctor!(params (P, MakeError), Fn(P) -> Result<S, MakeError>, |f, p, _io, _b| f(p));
impl_ctor!(
    params(P, WithIo),
    Fn(P, &mut IoInit<'_>) -> Result<S, MakeError>,
    |f, p, io, _b| f(p, io)
);
impl_ctor!(
    params(P, WithDef),
    Fn(P, &Bound<'_>) -> Result<S, MakeError>,
    |f, p, _io, b| f(p, b)
);

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;
    use crate::coordinator::MakeError;
    use crate::coordinator::ParamError;

    #[derive(Deserialize, JsonSchema)]
    struct Port {
        port: u16,
    }

    fn build(params: Port) -> Result<u16, MakeError> {
        match params.port {
            0 => Err(ParamError::Decode("port zero".into()).into()),
            port => Ok(port),
        }
    }

    /// Calls `build` as a fallible constructor.
    ///
    /// The turbofish is needed because `Fn(P) -> S` also matches `build`.
    fn ctor(params: &serde_json::Value) -> Result<u16, MakeError> {
        Ctor::<u16, (Port, MakeError)>::make(
            &build,
            Params(params),
            &mut IoInit::empty("a"),
            &Bound::empty(),
        )
    }

    #[test]
    fn test_fallible_constructor() {
        assert_eq!(ctor(&json!({ "port": 7 })), Ok(7));
    }

    #[test]
    fn test_constructor_error() {
        assert_eq!(
            ctor(&json!({ "port": 0 })),
            Err(ParamError::Decode("port zero".into()).into())
        );
    }

    #[derive(Deserialize, JsonSchema)]
    struct Len {
        len: usize,
    }

    struct Bufs(Vec<crate::io::Buf>);

    fn with_io(io: &mut IoInit<'_>) -> Result<Bufs, MakeError> {
        Ok(Bufs(vec![io.alloc(4)?]))
    }

    fn sized(p: Len, io: &mut IoInit<'_>) -> Result<Bufs, MakeError> {
        match p.len {
            0 => Err(ParamError::Decode("zero".into()).into()),
            len => Ok(Bufs(vec![io.alloc(len)?])),
        }
    }

    fn make<M, C: Ctor<Bufs, M>>(
        ctor: C,
        params: &serde_json::Value,
    ) -> Result<Vec<usize>, MakeError> {
        let arena = std::rc::Rc::new(crate::io::Arena::new());
        let mut init = IoInit::new(&arena, "a");
        let bufs = ctor.make(Params(params), &mut init, &Bound::empty())?;
        init.finish();
        Ok(bufs.0.iter().map(|b| b.capacity()).collect())
    }

    #[test]
    fn test_io_forms_allocate() {
        assert_eq!(make(with_io, &serde_json::Value::Null), Ok(vec![4]));
        assert_eq!(make(sized, &json!({ "len": 7 })), Ok(vec![7]));
        assert!(make(sized, &json!({ "len": 0 })).is_err());
        assert!(
            <fn(Len, &mut IoInit<'_>) -> Result<Bufs, MakeError> as Ctor<Bufs, (Len, WithIo)>>::schema()
                .is_some()
        );
    }

    #[test]
    fn test_plain_forms_ignore_io() {
        let arena = std::rc::Rc::new(crate::io::Arena::new());
        let mut init = IoInit::new(&arena, "a");
        assert_eq!(
            Ctor::<u16, ()>::make(&|| 5u16, Params(&json!(null)), &mut init, &Bound::empty()),
            Ok(5)
        );
        init.finish();
        assert_eq!(arena.region().map(|(_, len)| len), Some(0));
    }

    #[test]
    fn test_bad_params_skip_an_io_constructor() {
        let ran = core::cell::Cell::new(false);
        let ctor = |p: Len, io: &mut IoInit<'_>| {
            ran.set(true);
            sized(p, io)
        };
        assert!(matches!(
            make(ctor, &json!({ "len": "x" })),
            Err(MakeError::Params(ParamError::Decode(_)))
        ));
        assert!(!ran.get());
    }

    #[test]
    fn test_invalid_params_skip_constructor() {
        assert!(matches!(
            ctor(&json!({ "port": "eight" })),
            Err(MakeError::Params(ParamError::Decode(_)))
        ));
        let schema = <fn(Port) -> Result<u16, MakeError> as Ctor<u16, (Port, MakeError)>>::schema();
        assert!(schema.expect("a params schema").get().contains("port"));
    }
}
