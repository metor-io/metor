//! What a class holds, and how it is laid out in memory.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use salsa::{Database, SalsaValue};

use super::protocols::protocol_errors;
use super::{Float, Instance, Int, Reader, Ty, grows, type_params, written_type_params};
use crate::db::{Def, DefKind, method_name, resolve};
use crate::syntax::{Error, Span, is_empty, name_of};

/// What the head of a class says, with the types found.
#[derive(Clone, Debug, Default, PartialEq, SalsaValue)]
pub(crate) struct Class<'db> {
    /// Whether it is made with a value for each field. One that is not is made
    /// by its `__init__`, or only by a host if it has none.
    pub dataclass: bool,
    /// Where `@derive(Copy)` is, if it is there.
    pub copy: Option<Span>,
    /// Empty for an enum.
    pub fields: Vec<Field<'db>>,
    /// The protocols that it names, and those that they extend, each without the
    /// `Self`.
    pub protocols: Vec<Instance<'db>>,
    /// The `X` of an `Impl[P, X]`, whose first protocol is the `P`.
    pub target: Option<Ty<'db>>,
    /// The name and number of each member of an enum.
    pub members: Vec<(Name, i128)>,
    pub errors: Vec<Error>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Field<'db> {
    pub name: Name,
    pub ty: Ty<'db>,
    pub has_default: bool,
}

impl Class<'_> {
    pub(crate) fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }

    /// The smallest unsigned integer that holds every member of an enum.
    pub(crate) fn repr(&self) -> Int {
        let max = self.members.iter().map(|(_, value)| *value).max();
        [Int::U8, Int::U16, Int::U32]
            .into_iter()
            .find(|int| int.contains(max.unwrap_or(0)))
            .unwrap_or(Int::U64)
    }
}

/// A class's `__init__`, if it has one.
pub(crate) fn init<'db>(db: &'db dyn Database, class: Def<'db>) -> Option<Def<'db>> {
    resolve(db, class.file(db), method_name(class.name(db), "__init__"))
}

#[salsa::tracked(cycle_result = class_cycle)]
pub fn class<'db>(db: &'db dyn Database, def: Def<'db>) -> Class<'db> {
    let mut class = Class::default();
    if def.kind(db) == DefKind::Signal {
        class.fields = crate::check::signal_fields(db, def);
        let (_, errors) = written_type_params(db, def);
        class.errors.extend_from_slice(errors);
        return class;
    }
    if let Some(made) = def.made(db) {
        let fields = made.fields.iter().enumerate();
        let fields = fields.map(|(i, ty)| Field {
            name: Name::from(format!("{i}")),
            ty: *ty,
            has_default: false,
        });
        class.fields = fields.collect();
        return class;
    }
    let ast::Stmt::ClassDef(written) = def.tree(db) else {
        return class;
    };
    let is_enum = def.kind(db) == DefKind::Enum;
    let is_protocol = def.kind(db) == DefKind::Protocol;
    let init = init(db, def);
    class.head(written, is_enum);
    if is_protocol && let Some(decorator) = written.decorator_list.first() {
        class.error(decorator.range, "a protocol has no decorators");
    }
    if class.dataclass
        && let Some(init) = init
    {
        class.error(init.name_span(db), "this class already has an `__init__`");
    }
    let mut reader = Reader::new(db, def.file(db));
    let (params, errors) = written_type_params(db, def);
    reader.scope.clone_from(params);
    class.errors.extend_from_slice(errors);
    let bases = written.arguments.iter().flat_map(|args| &args.args);
    if def.kind(db) == DefKind::Impl {
        class.target = reader.target(written, &mut class.protocols);
        class.errors.append(&mut reader.errors);
        return class;
    }
    for base in bases.skip(usize::from(is_enum)) {
        let message = match name_of(base) {
            Some("Protocol") => continue,
            _ if is_enum => "an enum cannot have a protocol yet",
            _ => {
                reader.add_protocol(base, &mut class.protocols);
                continue;
            }
        };
        class.error(base.range(), message);
    }
    for stmt in written.body.iter().filter(|stmt| !is_empty(stmt)) {
        let Some((name, ty, default)) = read_field(stmt, is_enum) else {
            let message = match stmt {
                ast::Stmt::FunctionDef(_) => "an enum's methods are not supported yet",
                _ => "a class body holds only fields",
            };
            class.error(stmt.range(), message);
            continue;
        };
        if class.field(name).is_some() || class.members.iter().any(|(other, _)| other == name) {
            class.error(stmt.range(), format!("`{name}` is declared twice"));
        }
        if is_protocol {
            class.error(stmt.range(), "a protocol cannot have a field yet");
        }
        let Some(ty) = ty else {
            class.member(name, default, stmt.range());
            continue;
        };
        if init.is_some() && default.is_some() {
            class.error(stmt.range(), "set this in `__init__`");
        }
        let mut ty = reader.ty(ty);
        if ty == Ty::None {
            class.error(stmt.range(), "a field cannot be only `None`");
            ty = Ty::Error;
        }
        if default.is_some() && params.iter().any(|param| ty.mentions(db, *param)) {
            class.error(stmt.range(), HAS_DEFAULT);
        }
        class.fields.push(Field {
            name: name.into(),
            ty,
            has_default: default.is_some(),
        });
    }
    if is_enum && class.members.is_empty() && class.errors.is_empty() {
        class.error(def.name_span(db), "an enum needs a member");
    }
    class.errors.append(&mut reader.errors);
    class
}

fn class_cycle<'db>(db: &'db dyn Database, _: salsa::Id, def: Def<'db>) -> Class<'db> {
    let mut class = Class::default();
    let message = match def.kind(db) {
        DefKind::Signal => super::reaches_itself(def.name(db)),
        _ => format!("`{}` needs itself as a protocol", def.name(db)),
    };
    class.error(def.name_span(db), message);
    class
}

/// Why something cannot have a default.
pub(super) const HAS_DEFAULT: &str = "a type parameter cannot be in what has a default yet";

/// The name, type, and default of a field. An enum's member has no type.
fn read_field(
    stmt: &ast::Stmt,
    is_enum: bool,
) -> Option<(&str, Option<&ast::Expr>, Option<&ast::Expr>)> {
    match stmt {
        ast::Stmt::AnnAssign(a) if !is_enum => {
            let name = name_of(&a.target)?;
            Some((name, Some(&*a.annotation), a.value.as_deref()))
        }
        ast::Stmt::Assign(a) if is_enum && a.targets.len() == 1 => {
            Some((name_of(&a.targets[0])?, None, Some(&*a.value)))
        }
        _ => None,
    }
}

/// The types that a class's fields have in source, and where.
pub(super) fn written_fields<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<(Ty<'db>, Span)> {
    let Some(written) = def.tree(db).as_class_def_stmt() else {
        return Vec::new();
    };
    let is_enum = def.kind(db) == DefKind::Enum;
    let fields = written.body.iter();
    let fields = fields.filter_map(|stmt| read_field(stmt, is_enum)?.1);
    let types = class(db, def).fields.iter().map(|field| field.ty);
    types.zip(fields.map(Ranged::range)).collect()
}

/// Whether a class has itself in it with a type that has its own in it, as in
/// `Slice[A[Slice[T]]]` for an `A[T]`. There would be no end to its instances.
#[salsa::tracked(returns(copy))]
pub fn class_grows<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    grows(db, def, |class| {
        let mut used = Vec::new();
        for field in &self::class(db, class).fields {
            field.ty.classes(db, &mut used);
        }
        used
    })
}

/// The default of the field that is at `slot`.
pub(crate) fn field_default<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    slot: usize,
) -> Option<&'db ast::Expr> {
    let class = def.tree(db).as_class_def_stmt()?;
    let mut fields = class.body.iter().filter_map(|stmt| read_field(stmt, false));
    fields.nth(slot)?.2
}

impl Class<'_> {
    fn error(&mut self, span: Span, message: impl Into<String>) {
        self.errors.push(Error::new(span, message));
    }

    /// Reads what is before a class's body.
    fn head(&mut self, written: &ast::StmtClassDef, is_enum: bool) {
        for decorator in &written.decorator_list {
            let called = decorator.expression.as_call_expr();
            let derived = called.filter(|call| name_of(&call.func) == Some("derive"));
            let derived = derived.map(|call| &call.arguments.args[..]);
            match (name_of(&decorator.expression), derived) {
                (Some("dataclass"), _) => self.dataclass = !is_enum,
                (_, Some([only])) if name_of(only) == Some("Copy") => {
                    self.copy = Some(decorator.range);
                }
                // What is not one is reported with its base.
                (Some("impl"), _) => {}
                (Some("export"), _) => {
                    self.error(decorator.range, "only a function can be exported");
                }
                _ => self.error(decorator.range, "unknown decorator"),
            }
        }
        if let Some(params) = written.type_params.as_ref().filter(|_| is_enum) {
            self.error(params.range, "an enum cannot be generic");
        }
        let Some(args) = &written.arguments else {
            return;
        };
        for keyword in &args.keywords {
            self.error(keyword.range, "class keyword arguments are not supported");
        }
    }

    fn member(&mut self, name: &str, value: Option<&ast::Expr>, span: Span) {
        let value = match value {
            Some(ast::Expr::NumberLiteral(number)) => match &number.value {
                ast::Number::Int(int) => int.as_u64().map(i128::from),
                _ => None,
            },
            // One more than the highest so far, as in Python.
            Some(ast::Expr::Call(call))
                if name_of(&call.func) == Some("auto") && call.arguments.is_empty() =>
            {
                let highest = self.members.iter().map(|(_, value)| *value).max();
                Some(highest.unwrap_or(0) + 1)
            }
            _ => None,
        };
        let Some(value) = value.filter(|value| Int::U64.contains(*value)) else {
            return self.error(span, "a member's value is an unsigned integer or `auto()`");
        };
        if self.members.iter().any(|(_, other)| *other == value) {
            self.error(span, "two members have this value");
        }
        self.members.push((name.into(), value));
    }
}

/// Finds what is wrong with a class itself, and not with its methods.
pub(crate) fn class_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let class = class(db, def);
    let mut errors = class.errors.clone();
    if class_grows(db, def) {
        let message = format!("`{}` uses itself with ever larger types", def.name(db));
        errors.push(Error::new(def.name_span(db), message));
        return errors;
    }
    let layout = layout(db, Instance::own(db, def));
    if is_recursive(db, def) {
        let message = match def.kind(db) {
            DefKind::Signal => super::reaches_itself(def.name(db)),
            _ => format!("`{}` contains itself", def.name(db)),
        };
        errors.push(Error::new(def.name_span(db), message));
        return errors;
    }
    if layout.size.size > MAX_SIZE {
        let message = format!("`{}` exceeds the maximum allowed size", def.name(db));
        errors.push(Error::new(def.name_span(db), message));
    }
    if let Some(span) = class.copy {
        // It is only Copy if its types are, so this asks what it is then.
        let params = type_params(db, def).iter();
        let types: Vec<_> = params
            .map(|param| param.constant_ty(db).map_or(Ty::Bool, |_| *param))
            .collect();
        let fields = class.fields.iter();
        for field in fields.filter(|field| !field.ty.replace(db, &types).is_copy(db)) {
            let message = format!("`{}.{}` is not Copy", def.name(db), field.name);
            errors.push(Error::new(span, message));
        }
    }
    errors.extend_from_slice(protocol_errors(db, def));
    errors
}

/// The most bytes that a value can take. A few more still fit a `u32`.
pub(crate) const MAX_SIZE: u32 = 1 << 30;

/// How much memory a type takes, as C lays it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Size {
    pub size: u32,
    pub align: u32,
}

impl Size {
    const ZERO: Size = Size { size: 0, align: 1 };

    /// Where something of size `next` goes after this, and the size of both.
    /// One that is too large is only a little over [`MAX_SIZE`].
    fn then(self, next: Size) -> (u32, Size) {
        let at = self.size.next_multiple_of(next.align);
        let end = (at + next.size).min(MAX_SIZE + 1);
        let align = self.align.max(next.align);
        (at, Size { size: end, align })
    }

    /// With room at its end, so that another can follow it.
    fn padded(self) -> Size {
        Size {
            size: self.size.next_multiple_of(self.align),
            align: self.align,
        }
    }
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Layout {
    pub size: Size,
    /// Where each field starts.
    pub offsets: Vec<u32>,
    /// Whether the class contains itself, so that no size is right.
    pub recursive: bool,
}

#[salsa::tracked(cycle_result = layout_cycle)]
pub fn layout<'db>(db: &'db dyn Database, of: Instance<'db>) -> Layout {
    let types = of.field_types(db);
    if types.len() < class(db, of.def(db)).fields.len() {
        return recursive(of, db);
    }
    in_order(db, &types)
}

/// Whether a class contains itself, whatever its types are.
pub(crate) fn is_recursive<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    layout(db, Instance::own(db, def)).recursive
}

/// Lays values out one after another.
fn in_order<'db>(db: &'db dyn Database, types: &[Ty<'db>]) -> Layout {
    let mut all = Size::ZERO;
    let mut offsets = Vec::with_capacity(types.len());
    for ty in types {
        let (at, after) = all.then(size(db, *ty));
        offsets.push(at);
        all = after;
    }
    Layout {
        size: all.padded(),
        offsets,
        recursive: false,
    }
}

/// Where a field of a class, or a part of a tuple, starts.
pub(crate) fn field_offset<'db>(db: &'db dyn Database, of: Ty<'db>, field: usize) -> u32 {
    match of {
        Ty::Class(of) => layout(db, of).offsets[field],
        Ty::Array(array) => size(db, array.of(db)).size.saturating_mul(field as u32),
        Ty::Slice(_) => ADDRESS.size * field as u32,
        _ => in_order(db, &of.fields(db)).offsets[field],
    }
}

fn layout_cycle<'db>(db: &'db dyn Database, _: salsa::Id, of: Instance<'db>) -> Layout {
    recursive(of, db)
}

/// The layout of a class that has no end.
fn recursive<'db>(of: Instance<'db>, db: &'db dyn Database) -> Layout {
    Layout {
        size: Size::ZERO,
        offsets: vec![0; class(db, of.def(db)).fields.len()],
        recursive: true,
    }
}

/// How much memory an address takes, on every machine.
pub(crate) const ADDRESS: Size = Size { size: 8, align: 8 };

/// The types of all that is in a class, for [`Ty::contents`].
#[salsa::tracked(returns(deref), cycle_result = no_contents)]
pub fn class_contents<'db>(db: &'db dyn Database, of: Instance<'db>) -> Vec<Ty<'db>> {
    let fields = of.field_types(db).into_iter();
    fields.flat_map(|ty| ty.contents(db)).collect()
}

/// A class that contains itself is an error elsewhere.
fn no_contents<'db>(_: &'db dyn Database, _: salsa::Id, _: Instance<'db>) -> Vec<Ty<'db>> {
    Vec::new()
}

/// How much memory a value takes. An optional one is what is in it, and then a
/// byte that is 1 if it is there. So the address of one is also the address of
/// what is in it. A union is the same, but the byte says which class it is.
pub(crate) fn size<'db>(db: &'db dyn Database, ty: Ty<'db>) -> Size {
    const TAG: Size = Size { size: 1, align: 1 };
    let bytes = match ty {
        Ty::Int(int) => int.bits() / 8,
        Ty::Enum(def) => class(db, def).repr().bits() / 8,
        Ty::Float(Float::F32) => 4,
        Ty::Float(Float::F64) => 8,
        Ty::Bool => 1,
        Ty::None | Ty::Error => return Size::ZERO,
        // Only the borrow checker looks at a function that still has one.
        Ty::Param { .. } | Ty::Const(_) => return Size::ZERO,
        Ty::Unknown { .. } => unreachable!("the checker settles every type"),
        Ty::Class(of) => return layout(db, of).size,
        Ty::Tuple(_) => return in_order(db, &ty.fields(db)).size,
        Ty::Array(of) => {
            let one = size(db, of.of(db));
            let len = of.count(db).unwrap_or_default();
            return Size {
                size: one.size.saturating_mul(len).min(MAX_SIZE + 1),
                ..one
            };
        }
        Ty::Slice(_) => {
            return Size {
                size: 2 * ADDRESS.size,
                ..ADDRESS
            };
        }
        Ty::Option(_) | Ty::Union(_) => {
            let inside = Size {
                size: tag_offset(db, ty),
                align: match ty {
                    Ty::Union(of) => {
                        let all = of.all(db).iter().map(|ty| size(db, *ty).align);
                        all.max().unwrap_or(1)
                    }
                    ty => size(db, ty.payload(db)).align,
                },
            };
            return inside.then(TAG).1.padded();
        }
    };
    Size {
        size: bytes,
        align: bytes,
    }
}

/// Where the byte is that says what is in an optional or a union.
pub(crate) fn tag_offset<'db>(db: &'db dyn Database, ty: Ty<'db>) -> u32 {
    match ty {
        Ty::Union(of) => {
            let all = of.all(db).iter().map(|ty| size(db, *ty).size);
            all.max().unwrap_or(0)
        }
        ty => size(db, ty.payload(db)).size,
    }
}
