//! Type parameters, and what replaces them.

use std::collections::HashSet;

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use salsa::{Database, SalsaValue};
use smallvec::{SmallVec, smallvec};

use super::functions::RETURNS_SLICE;
use super::{ParamKind, Reader, Ty, class, class_grows, init, signature};
use crate::db::{Def, DefKind, prelude};
use crate::syntax::Error;

/// The `T` of `def f[T](..)`. Only what is in that function has it in a type, so
/// it does not say which function that is.
#[salsa::interned(debug)]
pub(crate) struct TypeParam<'db> {
    #[returns(ref)]
    pub(crate) name: Name,
    /// Its place among those of the function.
    #[returns(copy)]
    pub(crate) index: usize,
    #[returns(ref)]
    pub(crate) bound: Bound<'db>,
}

/// What is known of a type parameter, which is all that a body can use.
#[derive(Clone, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Bound<'db> {
    /// `T`, of which a value can be moved, lent, and copied by `copy(x)`, or a
    /// `T: Filter & Copy`, which has all of these as well.
    Type(Needs<'db>),
    /// `T: (f32, f64)`, which are numbers.
    OneOf(Vec<Ty<'db>>),
    /// `N: u32`, which is a constant of this type.
    Const(Ty<'db>),
}

/// What the types have that a `T` can stand for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) struct Needs<'db> {
    /// `T: Copy`
    pub copy: bool,
    /// `T: Eq`, two of which `==` compares.
    pub eq: bool,
    /// `T: Filter`, a class that names it. Each has every type but the `Self`,
    /// which is the `T`.
    pub protocols: Vec<Instance<'db>>,
}

impl<'db> Bound<'db> {
    pub(crate) fn needs(&self) -> Option<&Needs<'db>> {
        match self {
            Bound::Type(needs) => Some(needs),
            _ => None,
        }
    }
}

/// A constant that a type has in it, such as the length of an array.
#[salsa::interned(debug)]
pub(crate) struct Const<'db> {
    /// An integer, a `bool`, or an enum.
    #[returns(copy)]
    pub(crate) ty: Ty<'db>,
    /// Is 1 for `True`, and the number of an enum's member.
    #[returns(copy)]
    pub(crate) value: i128,
}

impl<'db> Const<'db> {
    /// How source writes it, without the `Literal` around it.
    pub(crate) fn show(self, db: &'db dyn Database) -> String {
        let value = self.value(db);
        match self.ty(db) {
            Ty::Bool if value == 0 => "False".into(),
            Ty::Bool => "True".into(),
            Ty::Enum(def) => {
                let mut members = class(db, def).members.iter();
                let member = members.find(|(_, number)| *number == value);
                let member = member.map_or("_", |(name, _)| name);
                format!("{}.{member}", def.name(db))
            }
            _ => value.to_string(),
        }
    }
}

/// The type parameters that a function or a class has, each a [`Ty::Param`]. Those
/// of a method start with its class's.
pub(crate) fn type_params<'db>(db: &'db dyn Database, def: Def<'db>) -> &'db [Ty<'db>] {
    &written_type_params(db, def).0
}

/// Reads the [`type_params`], and finds what is wrong with them.
#[salsa::tracked(returns(ref), cycle_result = params_cycle)]
pub fn written_type_params<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
) -> (Vec<Ty<'db>>, Vec<Error>) {
    if let Some(made) = def.made(db) {
        return (made.scope.clone(), Vec::new());
    }
    let mut reader = Reader::new(db, def.file(db));
    let written = match def.tree(db) {
        ast::Stmt::FunctionDef(f) => f.type_params.as_deref(),
        ast::Stmt::ClassDef(class) => class.type_params.as_deref(),
        _ => None,
    };
    if let Some((class, _)) = def.method(db) {
        reader.scope = type_params(db, class).to_vec();
    }
    reader.scope.extend(protocol_self(db, def));
    if let Some(written) = written {
        reader.type_params(written);
    }
    let class = def.method(db).map(|(class, _)| class);
    // Those of a signal's two methods are its own.
    let has_own = class.is_none_or(|class| class.kind(db) != DefKind::Signal);
    if let Some(f) = def.function(db).filter(|_| has_own) {
        reader.class = class;
        reader.function_params(f);
    }
    (reader.scope, reader.errors)
}

/// The `Self` of a protocol, which is its first type parameter.
fn protocol_self<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Ty<'db>> {
    let of = TypeParam::new(
        db,
        Name::new_static("Self"),
        0,
        Bound::Type(Needs::default()),
    );
    let kind = ParamKind::Type;
    (def.kind(db) == DefKind::Protocol).then_some(Ty::Param { of, kind })
}

fn params_cycle<'db>(
    db: &'db dyn Database,
    _: salsa::Id,
    def: Def<'db>,
) -> (Vec<Ty<'db>>, Vec<Error>) {
    let message = format!("`{}` needs itself for its type parameters", def.name(db));
    let params = protocol_self(db, def).into_iter().collect();
    (params, vec![Error::new(def.name_span(db), message)])
}

/// A function or a class with a type for each of its type parameters, if it has
/// any. This is what is compiled, called, and laid out. A method has those of its
/// class, and then its own.
#[salsa::interned(debug)]
pub(crate) struct Instance<'db> {
    #[returns(copy)]
    pub(crate) def: Def<'db>,
    #[returns(deref)]
    pub(crate) types: Vec<Ty<'db>>,
}

impl<'db> Instance<'db> {
    /// The one that the borrow checker looks at, instead of at each that is
    /// called. A `T` stays one, but a number is any of those that it can be, and a
    /// constant any at all, since they all borrow nothing.
    pub(crate) fn generic(db: &'db dyn Database, def: Def<'db>) -> Self {
        let params = type_params(db, def).iter();
        Instance::new(db, def, params.map(|ty| ty.example(db)).collect::<Vec<_>>())
    }

    /// The one that its own source is about, in which each `T` is a `T`.
    pub(crate) fn own(db: &'db dyn Database, def: Def<'db>) -> Self {
        Instance::new(db, def, type_params(db, def).to_vec())
    }

    pub(crate) fn node_count(self, db: &'db dyn Database) -> usize {
        self.types(db).iter().map(|ty| ty.node_count(db)).sum()
    }

    /// The C function that this is, if it is an extern. There is one for each type,
    /// as in `nox_inverse_f64`.
    pub(crate) fn external(self, db: &'db dyn Database) -> Option<String> {
        let mut name = signature(db, self.def(db)).external.clone()?;
        for ty in self.types(db) {
            if !matches!(ty, Ty::Const(_)) {
                name += &format!("_{}", ty.show(db));
            }
        }
        Some(name)
    }

    /// The constants that it is for. An extern gets these after its arguments.
    pub(crate) fn constants(self, db: &'db dyn Database) -> impl Iterator<Item = Const<'db>> {
        let types = self.types(db).iter();
        types.filter_map(|ty| match ty {
            Ty::Const(constant) => Some(*constant),
            _ => None,
        })
    }

    /// How messages name it, such as `f` or `f[i32]`.
    pub(crate) fn show(self, db: &'db dyn Database) -> String {
        if let Some(shown) = self.show_function(db) {
            return shown;
        }
        let name = self.def(db).name(db);
        let shown = match self.types(db) {
            [] => name.to_string(),
            types => format!("{name}[{}]", show_all(db, types)),
        };
        match self.def(db).kind(db) {
            DefKind::Signal => format!("Started[{shown}]"),
            _ => shown,
        }
    }

    pub(crate) fn replace(self, db: &'db dyn Database, types: &[Ty<'db>]) -> Self {
        if self.types(db).is_empty() {
            return self;
        }
        let all = self.types(db).iter();
        let all: Vec<_> = all.map(|ty| ty.replace(db, types)).collect();
        Instance::new(db, self.def(db), all)
    }
}

impl<'db> Ty<'db> {
    /// This type with one of `types` instead of each type parameter.
    pub(crate) fn replace(self, db: &'db dyn Database, types: &[Ty<'db>]) -> Ty<'db> {
        if types.is_empty() {
            return self;
        }
        if let Ty::Param { of, .. } = self {
            return types[of.index(db)];
        }
        let parts = self.inside(db);
        if parts.is_empty() {
            return self;
        }
        let parts: SmallVec<[_; 4]> = parts.iter().map(|ty| ty.replace(db, types)).collect();
        self.with_inside(db, &parts)
    }

    /// The length `len`, as a type has it.
    pub(crate) fn length(db: &'db dyn Database, len: u32) -> Ty<'db> {
        Ty::Const(Const::new(db, Ty::U32, i128::from(len)))
    }

    /// The type of the constant that this is, or stands for, if it is no type.
    pub(crate) fn constant_ty(self, db: &'db dyn Database) -> Option<Ty<'db>> {
        match self {
            Ty::Const(of) => Some(of.ty(db)),
            Ty::Param { of, .. } => match of.bound(db) {
                Bound::Const(ty) => Some(*ty),
                _ => None,
            },
            _ => None,
        }
    }

    /// One that a type parameter can stand for, or itself if that can be anything.
    fn example(self, db: &'db dyn Database) -> Ty<'db> {
        let Some(ty) = self.constant_ty(db) else {
            return self.each(db)[0];
        };
        let value = match ty {
            Ty::Enum(def) => class(db, def)
                .members
                .first()
                .map_or(0, |(_, value)| *value),
            // What comes after a `while N` has to be looked at.
            Ty::Bool => 0,
            // An array that has something in it.
            _ => 1,
        };
        Ty::Const(Const::new(db, ty, value))
    }

    /// The types that it can stand for, which is only itself unless it is a type
    /// parameter that lists them.
    pub(crate) fn each(self, db: &'db dyn Database) -> SmallVec<[Ty<'db>; 4]> {
        if let Ty::Param { of, .. } = self
            && let Bound::OneOf(all) = of.bound(db)
        {
            return all.as_slice().into();
        }
        smallvec![self]
    }

    /// What is in a `MaybeUninit` once that is set, or this type if it is no such.
    pub(crate) fn once_set(self, db: &'db dyn Database) -> Ty<'db> {
        match self {
            Ty::Class(of) if prelude(db, "MaybeUninit") == Some(of.def(db)) => {
                of.types(db)[0].once_set(db)
            }
            _ => self,
        }
    }

    /// Whether source would name `other` to write this type.
    pub(crate) fn mentions(self, db: &'db dyn Database, other: Ty<'db>) -> bool {
        self == other || self.inside(db).iter().any(|ty| ty.mentions(db, other))
    }

    /// Says why this type parameter cannot be a `ty`, if it cannot. `types` has what those
    /// before it are.
    pub(crate) fn unfit(
        self,
        db: &'db dyn Database,
        ty: Ty<'db>,
        types: &[Ty<'db>],
    ) -> Option<String> {
        let Ty::Param { of, .. } = self else {
            unreachable!("only a type parameter is one");
        };
        let (name, shown) = (of.name(db), ty.show(db));
        match (of.bound(db), ty) {
            (Bound::Const(_), _) => None,
            (_, Ty::None) => Some(format!("needs a type for `{name}`, not `None`")),
            // It would need two ways to say that nothing is there.
            (_, Ty::Option(_)) => Some(format!(
                "cannot have an optional for `{name}` yet, and this is a `{shown}`"
            )),
            (Bound::OneOf(all), _) => {
                let fits = ty.each(db).iter().all(|ty| all.contains(ty));
                let all: Vec<_> = all.iter().map(|ty| format!("`{}`", ty.show(db))).collect();
                let all = all.join(" or ");
                (!fits).then(|| format!("works on {all}, not on `{shown}`"))
            }
            (Bound::Type(needs), _) if needs.copy && !ty.is_copy(db) => Some(format!(
                "needs a `{name}` that is Copy, and `{shown}` is not"
            )),
            (Bound::Type(needs), _) if needs.eq && !ty.has_equality(db) => Some(format!(
                "needs a `{name}` that `==` compares, and `{shown}` is not one"
            )),
            (Bound::Type(needs), _)
                if let Some(of) = needs.protocols.iter().find_map(|of| {
                    let of = of.replace(db, types);
                    let (_, returns) = of.as_call(db).unzip();
                    let is_lent = returns.is_some_and(|ty| ty.has_slice(db));
                    (is_lent || !ty.is_a(db, of)).then_some((of, is_lent))
                }) =>
            {
                let (of, is_lent) = of;
                if is_lent {
                    return Some(format!("takes a function, and {RETURNS_SLICE}"));
                }
                if let Some(function) = ty.function(db) {
                    return Some(function.why_not(db, of));
                }
                let is_function = of.as_call(db).is_some();
                let of = of.show(db);
                Some(match ty {
                    _ if is_function => format!("needs a `{of}`, and `{shown}` is none"),
                    Ty::Class(_) => {
                        format!("needs a `{name}` that names `{of}`, as in `class {shown}({of})`")
                    }
                    _ => format!("needs a class that names `{of}`, and `{shown}` is none"),
                })
            }
            // The body may copy it.
            _ if ty.is_host_made(db) => Some(format!(
                "cannot work on a `{shown}`, because only a host can make one"
            )),
            _ => None,
        }
    }

    /// Whether it is a class that names this protocol, or a `T` that has to be.
    fn is_a(self, db: &'db dyn Database, protocol: Instance<'db>) -> bool {
        match self {
            Ty::Class(_) | Ty::Array(_) | Ty::Slice(_) => {
                self.instance(db).is_some_and(|of| of.is_a(db, protocol))
            }
            Ty::Param { of, .. } => {
                let needs = of.bound(db).needs();
                let more = protocol.read_only(db);
                needs.is_some_and(|needs| {
                    let mut all = needs.protocols.iter();
                    all.any(|of| *of == protocol || Some(*of) == more)
                })
            }
            _ => false,
        }
    }

    /// Whether it has the `Self` of a protocol in it, which can be any class.
    pub(crate) fn has_self(self, db: &'db dyn Database) -> bool {
        match self {
            Ty::Param { of, .. } => of.name(db) == "Self",
            _ => self.inside(db).iter().any(|ty| ty.has_self(db)),
        }
    }

    /// Whether it has the `Self` of a protocol in it, or a `T: Seq[i32]`. Either can be
    /// any class that names the protocol, so what it can lend is not in its type.
    pub(crate) fn is_open(self, db: &'db dyn Database) -> bool {
        match self {
            Ty::Param { .. } => self.has_self(db) || self.has_methods(db),
            _ => self.inside(db).iter().any(|ty| ty.is_open(db)),
        }
    }

    /// How many types source names to write it.
    pub(crate) fn node_count(self, db: &'db dyn Database) -> usize {
        let parts = self.inside(db).into_iter();
        1 + parts.map(|ty| ty.node_count(db)).sum::<usize>()
    }

    /// Whether two types are one, or one class with other types.
    pub(crate) fn has_name_of(self, db: &'db dyn Database, other: Ty<'db>) -> bool {
        match (self, other) {
            (Ty::Class(a), Ty::Class(b)) => a.def(db) == b.def(db),
            (a, b) => a == b,
        }
    }

    /// Says why a class in this type cannot have the types that it has there, if
    /// one cannot.
    pub(crate) fn misfit(self, db: &'db dyn Database) -> Option<String> {
        if let Ty::Class(of) = self {
            let types = of.types(db);
            let mut both = type_params(db, of.def(db)).iter().zip(types);
            if let Some(reason) = both.find_map(|(param, ty)| param.unfit(db, *ty, types)) {
                return Some(format!("`{}` {reason}", of.def(db).name(db)));
            }
        }
        self.inside(db).iter().find_map(|ty| ty.misfit(db))
    }

    /// Adds each class that source names to write this type.
    pub(super) fn classes(self, db: &'db dyn Database, all: &mut Vec<Instance<'db>>) {
        if let Ty::Class(of) = self {
            all.push(of);
        }
        for part in self.inside(db) {
            part.classes(db, all);
        }
    }

    /// Whether source cannot make one, or something in it.
    pub(crate) fn is_host_made(self, db: &'db dyn Database) -> bool {
        self.contents(db).iter().any(|ty| match ty {
            Ty::Class(of) => {
                let def = of.def(db);
                !of.is_function(db) && !class(db, def).dataclass && init(db, def).is_none()
            }
            _ => false,
        })
    }
}

impl<'db> Instance<'db> {
    /// The type of a field of a class.
    pub(crate) fn field_ty(self, db: &'db dyn Database, field: usize) -> Ty<'db> {
        class(db, self.def(db)).fields[field]
            .ty
            .replace(db, self.types(db))
    }

    /// The types of the fields of a class. One that uses itself with ever larger
    /// types has none, because there would be no end to them.
    pub(crate) fn field_types(self, db: &'db dyn Database) -> SmallVec<[Ty<'db>; 4]> {
        if !self.types(db).is_empty() && class_grows(db, self.def(db)) {
            return SmallVec::new();
        }
        let fields = 0..class(db, self.def(db)).fields.len();
        fields.map(|field| self.field_ty(db, field)).collect()
    }
}

/// How source writes these types, one after another.
pub(crate) fn show_all<'db>(db: &'db dyn Database, types: &[Ty<'db>]) -> String {
    let types: Vec<_> = types.iter().map(|ty| ty.show(db)).collect();
    types.join(", ")
}

/// Whether a type parameter of `def` becomes a part of itself, by way of what each
/// function or class uses.
pub(crate) fn grows<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    uses: impl Fn(Def<'db>) -> Vec<Instance<'db>>,
) -> bool {
    (0..type_params(db, def).len()).any(|param| param_grows(db, def, param, &uses))
}

/// Follows one type parameter to all that it becomes, or becomes a part of.
fn param_grows<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    start: usize,
    uses: impl Fn(Def<'db>) -> Vec<Instance<'db>>,
) -> bool {
    let mut seen = HashSet::new();
    let mut waiting = vec![(def, start, false)];
    while let Some((user, param, has_grown)) = waiting.pop() {
        let ty = type_params(db, user)[param];
        for used in uses(user) {
            for (i, passed) in used.types(db).iter().enumerate() {
                let next = (used.def(db), i, has_grown || *passed != ty);
                if !passed.mentions(db, ty) || !seen.insert(next) {
                    continue;
                }
                if next == (def, start, true) {
                    return true;
                }
                waiting.push(next);
            }
        }
    }
    false
}
