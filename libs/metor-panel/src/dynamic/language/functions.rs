//! What an expression can call.

/// Where a function's code is, which decides how a call to it is rewritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    /// metor-lang has it in every module.
    Builtin,
    /// It has to be imported from metor-lang's `math`.
    Math,
    /// It has to be imported from `library.py`.
    Library,
    /// As `Library`, and it takes the time before what is written.
    Clock,
    /// There is no such function: the rewriting makes something else of it.
    Special,
}

/// One function: what to call it, and what a completion says about it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Function {
    pub name: &'static str,
    pub params: &'static [&'static str],
    /// The type of its result. For reading only.
    pub returns: &'static str,
    pub origin: Origin,
}

const fn function(
    origin: Origin,
    name: &'static str,
    params: &'static [&'static str],
    returns: &'static str,
) -> Function {
    Function {
        name,
        params,
        returns,
        origin,
    }
}

/// In the order to offer them: everyday arithmetic first, waves last.
pub(super) const FUNCTIONS: &[Function] = {
    use Origin::{Builtin, Clock, Library, Math, Special};
    &[
        function(Builtin, "abs", &["x"], "number"),
        function(Builtin, "min", &["a", "b"], "number"),
        function(Builtin, "max", &["a", "b"], "number"),
        function(Builtin, "clamp", &["x", "lo", "hi"], "number"),
        function(Builtin, "round", &["x"], "f64"),
        function(Builtin, "f64", &["x"], "f64"),
        function(Builtin, "i64", &["x"], "i64"),
        function(Builtin, "usize", &["x"], "usize"),
        function(Math, "sqrt", &["x"], "f64"),
        function(Math, "floor", &["x"], "f64"),
        function(Math, "ceil", &["x"], "f64"),
        function(Math, "trunc", &["x"], "f64"),
        function(Library, "sign", &["x"], "f64"),
        function(Library, "lerp", &["a", "b", "t"], "f64"),
        function(Math, "pow", &["x", "y"], "f64"),
        function(Math, "hypot", &["x", "y"], "f64"),
        function(Math, "atan2", &["y", "x"], "f64"),
        function(Math, "copysign", &["x", "sign"], "f64"),
        function(Math, "degrees", &["x"], "f64"),
        function(Math, "radians", &["x"], "f64"),
        function(Math, "sin", &["x"], "f64"),
        function(Math, "cos", &["x"], "f64"),
        function(Math, "tan", &["x"], "f64"),
        function(Math, "asin", &["x"], "f64"),
        function(Math, "acos", &["x"], "f64"),
        function(Math, "atan", &["x"], "f64"),
        function(Math, "exp", &["x"], "f64"),
        function(Math, "log", &["x"], "f64"),
        function(Math, "log2", &["x"], "f64"),
        function(Math, "log10", &["x"], "f64"),
        function(Library, "sinh", &["x"], "f64"),
        function(Library, "cosh", &["x"], "f64"),
        function(Library, "tanh", &["x"], "f64"),
        function(Math, "isnan", &["x"], "bool"),
        function(Math, "isinf", &["x"], "bool"),
        function(Math, "isfinite", &["x"], "bool"),
        function(Special, "sum", &["v"], "f64"),
        function(Special, "mean", &["v"], "f64"),
        function(Special, "mean", &["x", "n"], "f64"),
        function(Builtin, "len", &["v"], "usize"),
        function(Builtin, "norm", &["v"], "f64"),
        function(Builtin, "dot", &["a", "b"], "f64"),
        function(Builtin, "cross", &["a", "b"], "Vec3"),
        function(Builtin, "outer", &["a", "b"], "Array"),
        function(Builtin, "diag", &["v"], "Array"),
        function(Builtin, "transpose", &["m"], "Array"),
        function(Special, "delta", &["x"], "f64"),
        function(Special, "deltat", &["component"], "f64"),
        function(Special, "window", &["x", "n"], "Array"),
        function(Special, "fft", &["v"], "Array"),
        function(Special, "now", &[], "Duration"),
        function(Special, "random", &[], "f64"),
        function(Clock, "sine", &["freq", "amp"], "f64"),
        function(Clock, "cosine", &["freq", "amp"], "f64"),
        function(Clock, "square", &["freq", "amp"], "f64"),
        function(Clock, "sawtooth", &["freq", "amp"], "f64"),
    ]
};

/// What `math` has that is not a function.
pub(super) const CONSTANTS: [&str; 5] = ["pi", "tau", "e", "inf", "nan"];

/// Types that an expression can name, to convert or to make a value.
pub(super) const TYPES: [&str; 22] = [
    "i8",
    "i16",
    "i32",
    "i64",
    "u8",
    "u16",
    "u32",
    "u64",
    "usize",
    "f32",
    "f64",
    "bool",
    "str",
    "Array",
    "Literal",
    "Vec3",
    "Mat3",
    "Mat6",
    "Quat",
    "Timestamp",
    "Duration",
    "Slice",
];

/// The function called `name`. Those that share a name share an origin.
pub(super) fn find(name: &str) -> Option<&'static Function> {
    FUNCTIONS.iter().find(|function| function.name == name)
}
