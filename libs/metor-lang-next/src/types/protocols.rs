//! Protocols, which say what methods a class has. A class only has the ones that
//! it names, as in `class LowPass(Filter)`.
//!
//! The first type parameter of a protocol is `Self`, which is the class. So the
//! `f.step(x)` in the body of a `def run[T: Filter](f: T)` calls `Filter.step[T]`,
//! and an instance of that body calls the method that its class has.

use std::borrow::Cow;

use ruff_python_ast as ast;
use ruff_text_size::Ranged;
use salsa::Database;
use smallvec::SmallVec;

use super::functions::{APPLY, CALL, lends_to};
use super::generic::show_all;
use super::impls::impl_errors;
use super::read::{Param, Reader, Signature, signature};
use super::{Array, Instance, Mode, Slice, Ty, class, type_params};
use crate::db::{Def, DefKind, Project, defs, method_name, named, prelude, resolve};
use crate::syntax::{Error, Span, name_of};

/// Each operator that a class can have a method for, with that, and with the one that
/// the right side has.
pub(crate) const BINARY: [(&str, &str, &str); 13] = [
    ("+", "__add__", "__radd__"),
    ("-", "__sub__", "__rsub__"),
    ("*", "__mul__", "__rmul__"),
    ("@", "__matmul__", "__rmatmul__"),
    ("/", "__truediv__", "__rtruediv__"),
    ("//", "__floordiv__", "__rfloordiv__"),
    ("%", "__mod__", "__rmod__"),
    ("**", "__pow__", "__rpow__"),
    ("<<", "__lshift__", "__rlshift__"),
    (">>", "__rshift__", "__rrshift__"),
    ("&", "__and__", "__rand__"),
    ("|", "__or__", "__ror__"),
    ("^", "__xor__", "__rxor__"),
];

/// The same for operators with one side.
pub(crate) const UNARY: [(&str, &str); 3] =
    [("-", "__neg__"), ("+", "__pos__"), ("~", "__invert__")];

impl<'db> Reader<'db> {
    /// Reads `Filter` or `Seq[f64]`, as an instance that has every type but the
    /// `Self`. Reports an error and returns nothing if it is no protocol.
    pub(super) fn protocol(&mut self, expr: &ast::Expr) -> Option<Instance<'db>> {
        if self.is_function(expr) {
            return self.function(expr);
        }
        let (name, written) = match expr {
            ast::Expr::Subscript(of) => (&*of.value, Some(&*of.slice)),
            expr => (expr, None),
        };
        let def = named(self.db, self.file, name);
        let Some(def) = def.filter(|def| def.kind(self.db) == DefKind::Protocol) else {
            let name = name_of(name).unwrap_or("this");
            self.error(expr.range(), format!("`{name}` is not a protocol"));
            return None;
        };
        let params = &type_params(self.db, def)[1..];
        let types = match written {
            Some(written) => self.type_args(def, 1, written)?,
            None => vec![None; params.len()],
        };
        let types: Option<Vec<_>> = types.into_iter().collect();
        let Some(types) = types else {
            let (name, params) = (def.name(self.db), show_all(self.db, params));
            let message = format!("`{name}` needs types, as in `{name}[{params}]`");
            self.error(expr.range(), message);
            return None;
        };
        (!types.contains(&Ty::Error)).then(|| Instance::new(self.db, def, types))
    }

    /// Reads a protocol, and adds it and all that it extends.
    pub(super) fn add_protocol(&mut self, expr: &ast::Expr, all: &mut Vec<Instance<'db>>) {
        let Some(protocol) = self.protocol(expr) else {
            return;
        };
        if all
            .iter()
            .any(|other| other.def(self.db) == protocol.def(self.db))
        {
            self.error(expr.range(), "this protocol is named twice");
            return;
        }
        all.push(protocol);
        // The types of a parent are in terms of those of this one.
        let types = protocol.of_class(self.db, Ty::Error).types(self.db);
        for parent in &class(self.db, protocol.def(self.db)).protocols {
            let parent = parent.replace(self.db, types);
            if !all.contains(&parent) {
                all.push(parent);
            }
        }
    }
}

impl<'db> Instance<'db> {
    /// What `x.name(..)` calls, where `x` is a `ty`. For a `T: Filter`, that is a
    /// method of the protocol, with the `T` as its `Self`. There can be more than one
    /// if the `T` needs many.
    pub(crate) fn methods(db: &'db dyn Database, ty: Ty<'db>, name: &str) -> SmallVec<[Self; 1]> {
        let classes: SmallVec<[Self; 1]> = match ty {
            Ty::Class(_) | Ty::Array(_) | Ty::Slice(_) => ty.instance(db).into_iter().collect(),
            Ty::Param { of, .. } if let Some(needs) = of.bound(db).needs() => {
                let protocols = needs.protocols.iter();
                protocols
                    .map(|protocol| protocol.of_class(db, ty))
                    .collect()
            }
            _ => SmallVec::new(),
        };
        let found = classes.into_iter().filter_map(|of| {
            let class = of.def(db);
            let method = resolve(db, class.file(db), method_name(class.name(db), name))?;
            Some(Instance::new(db, method, of.types(db).to_vec()))
        });
        found.collect()
    }

    /// This protocol, with `class` as its `Self`.
    fn of_class(self, db: &'db dyn Database, class: Ty<'db>) -> Self {
        let types = std::iter::once(class).chain(self.types(db).iter().copied());
        Instance::new(db, self.def(db), types.collect::<Vec<_>>())
    }

    /// The method that a class has for this one, if this is a protocol's and its
    /// class is known.
    pub(crate) fn concrete(self, db: &'db dyn Database) -> Self {
        let Some((protocol, name)) = self.def(db).method(db) else {
            return self;
        };
        if protocol.kind(db) != DefKind::Protocol {
            return self;
        }
        match self.types(db)[0].given_by(db, protocol) {
            Some(of) if of.is_function(db) => of,
            Some(of) => {
                let class = of.def(db);
                let found = resolve(db, class.file(db), method_name(class.name(db), name));
                let found = match found.filter(|_| conforms(db, class)) {
                    Some(first) if first.version(db).is_some() => {
                        let wanted = self.signature(db);
                        wanted.met_by(db, first, of)
                    }
                    found => found,
                };
                match found {
                    Some(found) => Instance::new(db, found, of.types(db).to_vec()),
                    // Something else reports what is wrong.
                    None => self,
                }
            }
            None => self,
        }
    }

    /// The type that this class is. The prelude declares the two that are built in.
    pub(crate) fn ty(self, db: &'db dyn Database) -> Ty<'db> {
        let def = self.def(db);
        if def.file(db) == Project::get(db).prelude(db) {
            match (def.name(db).as_str(), self.types(db)) {
                ("Array", [of, len]) => return Ty::Array(Array::new(db, *of, *len)),
                ("Slice", [of]) => return Ty::Slice(Slice::new(db, *of)),
                _ => {}
            }
        }
        Ty::Class(self)
    }

    /// The name of this method, if it is one of `Array` or `Slice`.
    pub(crate) fn built_in(self, db: &'db dyn Database) -> Option<&'db str> {
        let def = self.def(db);
        let (class, name) = def.name(db).split_once('.')?;
        let is_built_in = matches!(class, "Array" | "Slice") && def.is_intrinsic(db);
        is_built_in.then_some(name)
    }

    /// Whether this class names a protocol.
    pub(crate) fn is_a(self, db: &'db dyn Database, protocol: Instance<'db>) -> bool {
        if self.is_function(db) {
            return self.meets(db, protocol);
        }
        let more = protocol.read_only(db);
        let all = class(db, self.def(db)).protocols.iter();
        let mut all = all.map(|named| named.replace(db, self.types(db)));
        all.any(|named| named == protocol || Some(named) == more)
    }
}

impl<'db> Ty<'db> {
    /// The class that this is, if it is one.
    pub(crate) fn instance(self, db: &'db dyn Database) -> Option<Instance<'db>> {
        let name = match self {
            Ty::Class(of) => return Some(of),
            Ty::Array(_) => "Array",
            Ty::Slice(_) => "Slice",
            _ => return None,
        };
        let def = resolve(db, Project::get(db).prelude(db), name.into())?;
        Some(Instance::new(db, def, self.inside(db).to_vec()))
    }
}

/// The signature that a call goes by to find what its result borrows. For a
/// protocol's method, that has every type but the `Self`.
pub(crate) fn declared<'db>(
    db: &'db dyn Database,
    callee: Instance<'db>,
) -> Cow<'db, Signature<'db>> {
    let (def, mut types) = (callee.def(db), callee.types(db).to_vec());
    match def.method(db) {
        Some((class, _)) if class.kind(db) == DefKind::Protocol => {
            types[0] = type_params(db, class)[0];
            Instance::new(db, def, types).signature(db)
        }
        _ => Cow::Borrowed(signature(db, def)),
    }
}

/// Whether a class has all that its protocols declare, and what its operators call is
/// as the prelude says. Of a protocol, only the latter.
#[salsa::tracked(returns(copy))]
pub(crate) fn conforms<'db>(db: &'db dyn Database, class: Def<'db>) -> bool {
    protocol_errors(db, class).is_empty()
}

/// Finds which methods a class does not have as its protocols declare them.
pub(super) fn protocol_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = match def.kind(db) {
        DefKind::Impl => impl_errors(db, def),
        _ => operator_errors(db, def),
    };
    if def.kind(db) == DefKind::Protocol {
        return errors;
    }
    let class = Instance::own(db, def);
    let own = def.self_ty(db);
    if own == Ty::Error {
        return errors;
    }
    for protocol in &self::class(db, def).protocols {
        // Something else gives the type of an `@impl` this one.
        if own
            .given_by(db, protocol.def(db))
            .is_some_and(|by| by.def(db) != def)
        {
            continue;
        }
        let of = protocol.of_class(db, own);
        for (declared, name) in methods_in(db, protocol.def(db)) {
            let found = resolve(db, def.file(db), method_name(def.name(db), name));
            if type_params(db, declared).len() > of.types(db).len() {
                // One with type parameters of its own is an error in the protocol.
                continue;
            }
            let wanted = Instance::new(db, declared, of.types(db).to_vec()).signature(db);
            let declared = signature(db, declared);
            let is_made = declared.lends.is_none() && declared.returns.has_self(db);
            if is_made && own.has_slice(db) {
                // Whoever calls it by the protocol could not know what that views.
                let message = format!(
                    "`{}` has a slice in it, so its `{name}` cannot return a `Self` yet",
                    def.name(db)
                );
                errors.push(Error::new(found.unwrap_or(def).name_span(db), message));
                continue;
            }
            if found.is_some_and(|first| wanted.met_by(db, first, class).is_some()) {
                continue;
            }
            let message = format!(
                "a `{}` has a `{}`",
                protocol.show(db),
                wanted.show(db, name)
            );
            let at = found.unwrap_or(def).name_span(db);
            errors.push(Error::new(at, message));
        }
    }
    errors
}

/// The methods that are written in a class or a protocol.
pub(super) fn methods_in<'db>(
    db: &'db dyn Database,
    of: Def<'db>,
) -> impl Iterator<Item = (Def<'db>, &'db str)> {
    let all = defs(db, of.file(db)).iter();
    all.filter_map(move |def| {
        let (class, name) = def.method(db)?;
        (class == of).then_some((*def, name))
    })
}

fn declares(db: &dyn Database, of: Def<'_>, name: &str) -> bool {
    methods_in(db, of).any(|(_, other)| other == name)
}

/// Finds methods that are named as if an operator called them, but that no protocol
/// of the class declares. Only the prelude has such protocols, as the compiler relies
/// on how the methods look.
fn operator_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let prelude = Project::get(db).prelude(db);
    if def.file(db) == prelude && def.kind(db) == DefKind::Protocol {
        return Vec::new();
    }
    let named = &class(db, def).protocols;
    let own = methods_in(db, def)
        .filter(|(_, name)| name.starts_with("__") && !["__init__", CALL, APPLY].contains(name));
    let (equality, own) = own.partition::<Vec<_>, _>(|(_, name)| [EQUALITY, SHOW].contains(name));
    let (contexts, own) = own
        .into_iter()
        .partition::<Vec<_>, _>(|(_, name)| [ENTER, EXIT].contains(name));
    let contexts = contexts.into_iter().filter_map(|(method, name)| {
        let sig = signature(db, method);
        let is_exit = name == EXIT;
        let is_right = sig.has_self
            && method.version(db).is_none()
            && sig.params.len() == 1
            && (sig.params[0].mode != Mode::Own || sig.params[0].ty.is_copy(db))
            && !(is_exit && sig.returns != Ty::None);
        let message = match is_exit {
            _ if is_right => return None,
            true => "this has to be `def __exit__(self, *_: object) -> None`, or take `mut[Self]`",
            false => "this has to take only `self`, which it cannot own",
        };
        Some(Error::new(method.name_span(db), message))
    });
    let (arithmetic, own) = own
        .into_iter()
        .partition::<Vec<_>, _>(|(_, name)| sides(name).is_some());
    let unnamed = own.into_iter().filter(|(_, name)| {
        let mut named = named.iter().map(|of| of.def(db));
        !named.any(|of| of.file(db) == prelude && declares(db, of, name))
    });
    let errors = unnamed.map(|(method, name)| {
        let mut all = defs(db, prelude).iter().copied();
        let of = all.find(|of| of.kind(db) == DefKind::Protocol && declares(db, *of, name));
        let message = match of {
            None => format!("no operator calls a `{name}` yet"),
            Some(of) if def.kind(db) == DefKind::Protocol => {
                format!("`{}` has this already; extend that", of.name(db))
            }
            Some(of) => {
                let (class, of) = (def.name(db), of.name(db));
                format!("only a class that names `{of}` has this, as in `class {class}({of}[..])`")
            }
        };
        Error::new(method.name_span(db), message)
    });
    let wrong = arithmetic.into_iter().filter_map(|(method, name)| {
        let sig = signature(db, method);
        let mut params = sig.params.iter();
        let is_right = sig.has_self
            && Some(sig.params.len()) == sides(name)
            && params.all(|p| p.mode != Mode::Change && !p.has_default && !p.keyword_only);
        let message = match sides(name) {
            _ if is_right => return None,
            Some(1) => format!("`{name}` takes only `self`, and does not change it"),
            _ => format!("`{name}` takes `self` and one value, and changes neither"),
        };
        Some(Error::new(method.name_span(db), message))
    });
    let equality = equality.into_iter().filter_map(|(method, name)| {
        let message = match def.kind(db) {
            _ if name == SHOW => match shows(db, method) {
                true => return None,
                false => "this has to be `def __str__(self) -> FixedStr[..]`, or `-> str`",
            },
            DefKind::Protocol => "a protocol cannot have this; write `T: Eq` for the `T`",
            _ if is_equality(db, method) => return None,
            _ => "this has to be `def __eq__(self, other: ref[Self]) -> bool`",
        };
        Some(Error::new(method.name_span(db), message))
    });
    errors
        .chain(wrong)
        .chain(equality)
        .chain(contexts)
        .collect()
}

/// Whether an `__eq__` looks as `==` relies on.
fn is_equality<'db>(db: &'db dyn Database, method: Def<'db>) -> bool {
    let sig = signature(db, method);
    let [own, other] = &sig.params[..] else {
        return false;
    };
    sig.has_self
        && method.version(db).is_none()
        && [own.mode, other.mode] == [Mode::Read; 2]
        && own.ty == other.ty
        && !other.keyword_only
        && (sig.returns, sig.lends) == (Ty::Bool, None)
}

/// Whether a `__str__` looks as an f-string relies on.
fn shows<'db>(db: &'db dyn Database, method: Def<'db>) -> bool {
    let sig = signature(db, method);
    let is_text = match sig.returns {
        Ty::Class(of) => ["str", "FixedStr"]
            .map(|name| prelude(db, name))
            .contains(&Some(of.def(db))),
        _ => false,
    };
    let reads = matches!(&sig.params[..], [own] if own.mode == Mode::Read);
    sig.has_self && method.version(db).is_none() && reads && is_text && sig.lends.is_none()
}

/// The method that says how an f-string shows a class, if it has one.
const SHOW: &str = "__str__";

/// What a `with` calls first, and last.
pub(crate) const ENTER: &str = "__enter__";
pub(crate) const EXIT: &str = "__exit__";

/// The method that `==` calls, if a class has one.
const EQUALITY: &str = "__eq__";

impl<'db> Ty<'db> {
    /// What `==` calls to compare two of them, if they have a class that says so.
    pub(crate) fn equality(self, db: &'db dyn Database) -> Option<Instance<'db>> {
        let Ty::Class(of) = self else {
            return None;
        };
        let class = of.def(db);
        let method = resolve(db, class.file(db), method_name(class.name(db), EQUALITY))?;
        if !is_equality(db, method) {
            return None;
        }
        let mut types = of.types(db).to_vec();
        // `self: ref[FixedList[S, N]]` says that an `S` is what the class has first.
        let takes = signature(db, method).params[0].ty.inside(db);
        for param in &type_params(db, method)[types.len()..] {
            let at = takes.iter().position(|ty| ty == param)?;
            types.push(types[at]);
        }
        Some(Instance::new(db, method, types))
    }
}

impl<'db> Instance<'db> {
    /// The types that this `__eq__` compares, by the `S: Eq` that it has itself.
    pub(super) fn compared(self, db: &'db dyn Database) -> SmallVec<[Ty<'db>; 4]> {
        let params = type_params(db, self.def(db)).iter();
        let both = params.zip(self.types(db));
        let compared = both.filter(|(param, _)| match param {
            Ty::Param { of, .. } => of.bound(db).needs().is_some_and(|needs| needs.eq),
            _ => false,
        });
        compared.map(|(_, ty)| *ty).collect()
    }
}

/// How many values the operator that calls a method of this name works on.
fn sides(name: &str) -> Option<usize> {
    let mut both = BINARY.iter();
    if both.any(|(_, left, right)| name == *left || name == *right) {
        return Some(2);
    }
    UNARY.iter().any(|(_, own)| name == *own).then_some(1)
}

impl<'db> Signature<'db> {
    pub(super) fn replace(&self, db: &'db dyn Database, types: &[Ty<'db>]) -> Self {
        let params = self.params.iter().map(|param| Param {
            ty: param.ty.replace(db, types),
            ..param.clone()
        });
        Signature {
            params: params.collect(),
            returns: self.returns.replace(db, types),
            ..self.clone()
        }
    }

    /// The version of a method of `class` that can be called as this says. It can take a
    /// copy of what this only lends.
    fn met_by(
        &self,
        db: &'db dyn Database,
        first: Def<'db>,
        class: Instance<'db>,
    ) -> Option<Def<'db>> {
        let mut all = first.versions(db).into_iter();
        all.find(|method| self.is_met_by(db, *method, class))
    }

    fn is_met_by(&self, db: &'db dyn Database, method: Def<'db>, class: Instance<'db>) -> bool {
        // It has the type parameters of its class, and none of its own.
        if type_params(db, method).len() != class.types(db).len() {
            return false;
        }
        let found = signature(db, method).replace(db, class.types(db));
        let mut params = self.params.iter().zip(&found.params);
        let is_same = params.all(|(wanted, found)| {
            // A caller cannot use the name of one that is only positional, nor know
            // of a default.
            // A `ref` to a scalar is that scalar.
            let is_value =
                wanted.ty.is_scalar() && ![wanted.mode, found.mode].contains(&Mode::Change);
            let is_lent = wanted.mode == Mode::Read && lends_to(db, found.ty, found.mode);
            let is_named = wanted.name == found.name || wanted.positional_only;
            is_named
                && wanted.ty == found.ty
                && (wanted.mode == found.mode || is_value || is_lent)
                && (wanted.positional_only || !found.positional_only)
                && wanted.keyword_only == found.keyword_only
        });
        is_same
            && self.params.len() == found.params.len()
            && (self.returns, self.lends) == (found.returns, found.lends)
            && found.has_self
    }

    /// How source writes it.
    pub(crate) fn show(&self, db: &'db dyn Database, name: &str) -> String {
        let mut all = Vec::new();
        let first_by_name = self.params.iter().position(|param| param.keyword_only);
        for (i, param) in self.params.iter().enumerate() {
            if first_by_name == Some(i) {
                all.push("*".into());
            }
            // One that is lent is a copy.
            let mode =
                Some(param.mode).filter(|mode| *mode == Mode::Change || !param.ty.is_scalar());
            let ty = moded(db, param.ty, mode);
            all.push(match (i, param.mode) {
                (1.., _) => format!("{}: {ty}", param.name),
                _ if !self.has_self => format!("{}: {ty}", param.name),
                (_, Mode::Read) => "self".into(),
                (_, Mode::Change) => "self: mut[Self]".into(),
                _ => "self: Self".into(),
            });
            let next = self.params.get(i + 1);
            if param.positional_only && next.is_none_or(|next| !next.positional_only) {
                all.push("/".into());
            }
        }
        let returns = moded(db, self.returns, self.lends);
        format!("def {name}({}) -> {returns}", all.join(", "))
    }
}

/// How source writes a type that is lent in this way.
fn moded<'db>(db: &'db dyn Database, ty: Ty<'db>, mode: Option<Mode>) -> String {
    let around = match mode {
        Some(Mode::Read) => "ref",
        Some(Mode::Change) => "mut",
        _ => return ty.show(db),
    };
    let inside = ty.payload(db).show(db);
    match ty {
        Ty::Option(_) => format!("{around}[{inside}] | None"),
        _ => format!("{around}[{inside}]"),
    }
}

/// Finds what a protocol's method has that only a class's can.
pub(super) fn declared_errors(
    f: &ast::StmtFunctionDef,
    is_static: bool,
) -> impl Iterator<Item = (Span, &'static str)> {
    let at = f.name.range;
    let body = f.body.iter().find(|stmt| !crate::syntax::is_empty(stmt));
    let mut params = f.parameters.iter_non_variadic_params();
    let default = params.find_map(|param| param.default.as_ref());
    let is_init = f.name.as_str() == "__init__";
    let all = [
        body.map(|stmt| (stmt.range(), "a protocol only declares this; write `...`")),
        default.map(|e| (e.range(), "a protocol's method cannot have a default yet")),
        (f.type_params.as_ref()).map(|p| (p.range, "a protocol's method cannot be generic yet")),
        is_static.then_some((at, "a protocol's method cannot be static yet")),
        is_init.then_some((at, "a protocol does not say how a class is made")),
    ];
    all.into_iter().flatten()
}
