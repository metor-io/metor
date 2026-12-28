//! Describes functions, classes, and log sites for the manifest.

use salsa::Database;

use crate::compiler::locate;
use crate::db::{Def, GenericArg, Instance, export};
use crate::lower::default_layout;
use crate::manifest::{
    self, ClassArg, Field, Function, Location, LogSite, Param, QUEUE_SIZE, Type,
};
use crate::mir::Site;
use crate::syntax::{ClassKind, Error, Head, Span};
use crate::types::{
    Class, Mode, Size, Ty, class, enumeration, init, is_quat, layout, signature, size,
    struct_layout, union_tag,
};

fn location<'db>(db: &'db dyn Database, def: Def<'db>, span: Span) -> Location {
    let file = def.file(db);
    let message = String::new();
    let found = locate(
        file.name(db),
        file.text(db),
        def.start(db),
        &Error { span, message },
    );
    Location {
        file: format!("{}.py", file.name(db)),
        line: found.line,
        column: found.column,
    }
}

pub(crate) fn log_site<'db>(db: &'db dyn Database, def: Def<'db>, site: &Site) -> LogSite {
    let Location { file, line, .. } = location(db, def, site.span);
    LogSite {
        level: site.level,
        message: site.message.clone(),
        file,
        line,
        size: site.size,
        fields: site.fields.clone(),
    }
}

/// Describes a function that `@export` marks.
pub(crate) fn function<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Function {
    let def = instance.def(db);
    let takes_self = matches!(def.head(db), Head::Function(head) if head.receiver.is_some());
    let returns = &signature(db, instance).returns;
    let (offsets, defaults) = default_layout(db, instance);
    let params = params(db, instance).zip(offsets);
    Function {
        name: def.name(db).into(),
        tag: export(db, def).clone().flatten(),
        doc: def.doc(db).into(),
        at: location(db, def, def.name_span(db)),
        params: params
            .map(|(param, default)| Param {
                default: *default,
                ..param
            })
            // Whoever makes a class only gives `__init__` what follows `self`.
            .skip(usize::from(takes_self))
            .collect(),
        defaults_size: defaults.size.size,
        returns: ty(db, returns),
        returns_size: size_of(db, returns).size,
    }
}

/// Describes how a host makes a class, if it can.
pub(crate) fn constructor<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<Function> {
    let def = instance.def(db);
    let Type::Class(described) = ty(db, &Ty::Struct(instance)) else {
        return None;
    };
    let name = described.constructor();
    if let Some(init) = init(db, instance) {
        return Some(Function {
            name,
            ..function(db, init)
        });
    }
    let fields = &class(db, instance).fields;
    if fields.iter().any(|field| field.default.is_none()) {
        return None;
    }
    Some(Function {
        name,
        tag: None,
        doc: String::new(),
        at: location(db, def, def.name_span(db)),
        params: Vec::new(),
        defaults_size: 0,
        returns: Type::None,
        returns_size: 0,
    })
}

/// Describes parameters, without their defaults.
fn params<'db>(db: &'db dyn Database, instance: Instance<'db>) -> impl Iterator<Item = Param> {
    let def = instance.def(db);
    let params = &signature(db, instance).params;
    params.iter().map(move |param| {
        let Size { size, align } = size_of(db, &param.ty);
        Param {
            name: param.name.clone(),
            at: location(db, def, param.span),
            mode: match param.mode {
                Mode::Read | Mode::Borrow => manifest::Mode::Read,
                Mode::Mut | Mode::Init => manifest::Mode::Mut,
                Mode::Own => manifest::Mode::Own,
            },
            positional_only: param.positional_only,
            keyword_only: param.keyword_only,
            ty: ty(db, &param.ty),
            size,
            align,
            default: None,
        }
    })
}

fn size_of<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Size {
    size(db, ty).unwrap_or(Size { size: 0, align: 1 })
}

fn full_name<'db>(db: &'db dyn Database, def: Def<'db>) -> String {
    format!("{}.{}", def.file(db).name(db), def.name(db))
}

/// Describes a type.
pub(crate) fn ty<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Type {
    Describer {
        db,
        inside: Vec::new(),
    }
    .ty(ty)
}

struct Describer<'db> {
    db: &'db dyn Database,
    /// The classes that are being described.
    inside: Vec<Instance<'db>>,
}

impl<'db> Describer<'db> {
    fn boxed(&mut self, ty: &Ty<'db>) -> Box<Type> {
        Box::new(self.ty(ty))
    }

    fn ty(&mut self, ty: &Ty<'db>) -> Type {
        let db = self.db;
        match ty {
            Ty::None => Type::None,
            Ty::Bool => Type::Bool,
            Ty::Array(element, dims) => {
                let shape = dims.iter().map(|dim| dim.known().unwrap_or(1));
                if element.is_number() {
                    return Type::Tensor {
                        element: element.display(db),
                        shape: shape.collect(),
                    };
                }
                shape
                    .rev()
                    .fold(self.ty(element), |element, len| Type::Array {
                        element: Box::new(element),
                        len,
                    })
            }
            Ty::FrameStr(len) => Type::Text {
                len: len.known().unwrap_or(1),
            },
            // One value, as nox's `Quaternion` is.
            Ty::Struct(def) if is_quat(db, *def) => Type::Tensor {
                element: "f64".into(),
                shape: vec![4],
            },
            Ty::Enum(def) => {
                let class = enumeration(db, *def);
                let members = class.members.iter();
                Type::Enum {
                    size: class.repr().bits() / 8,
                    members: members
                        .map(|(name, value)| (name.clone(), *value as u64))
                        .collect(),
                }
            }
            Ty::Struct(def) if self.inside.contains(def) => Type::Named(full_name(db, def.def(db))),
            Ty::Struct(def) => {
                self.inside.push(*def);
                let described = self.class(*def);
                self.inside.pop();
                Type::Class(described)
            }
            Ty::Option(inner) => Type::Option(self.boxed(inner)),
            Ty::Union(all) => Type::Union {
                members: all.iter().map(|ty| self.ty(ty)).collect(),
                tag: union_tag(db, all),
                size: size_of(db, ty).size,
            },
            Ty::FixedList(element, len) => Type::List {
                element: self.boxed(element),
                len: len.known().unwrap_or(1),
                size: size_of(db, ty).size,
            },
            Ty::Tuple(all) => {
                let offsets = struct_layout(db, all.iter()).offsets;
                let items = offsets.into_iter().zip(all);
                Type::Tuple {
                    items: items.map(|(at, ty)| (at, self.ty(ty))).collect(),
                    size: size_of(db, ty).size,
                }
            }
            Ty::Slice(element) => Type::Slice(self.boxed(element)),
            Ty::Str => Type::Str,
            Ty::Duration => Type::Scalar("i64".into()),
            Ty::Input(frame) => {
                let size = Size {
                    size: QUEUE_SIZE,
                    align: 8,
                };
                let args = vec![ClassArg::Type(self.ty(frame))];
                self.port("Input", args, size)
            }
            Ty::Int(_) | Ty::Float(_) | Ty::Timestamp | Ty::Param(_) | Ty::Error => {
                Type::Scalar(ty.display(db))
            }
        }
    }

    /// Describes one of the types that `metor.fsw` is to have.
    fn port(&self, name: &str, args: Vec<ClassArg>, size: Size) -> Type {
        Type::Class(manifest::Class {
            name: format!("metor.fsw.{name}"),
            full_name: format!("metor.fsw.{name}"),
            args,
            bases: Vec::new(),
            size: size.size,
            align: size.align,
            fields: Vec::new(),
        })
    }

    fn class(&mut self, of: Instance<'db>) -> manifest::Class {
        let db = self.db;
        let (class, layout) = (class(db, of), layout(db, of));
        let base = match class.kind {
            ClassKind::Frame => Some("metor.fsw.Frame"),
            ClassKind::State => Some("metor.fsw.State"),
            _ => None,
        };
        let args = of.args(db).iter();
        let args = args.map(|arg| match arg {
            GenericArg::Type(ty) => ClassArg::Type(self.ty(ty)),
            GenericArg::Size(size) => ClassArg::Size(size.known().unwrap_or(1)),
        });
        manifest::Class {
            name: full_name(db, of.def(db)),
            full_name: Ty::Struct(of).spell(db, true),
            args: args.collect(),
            bases: base.into_iter().map(String::from).collect(),
            size: layout.size.size,
            align: layout.size.align,
            fields: self.fields(class, &layout.offsets),
        }
    }

    fn fields(&mut self, class: &Class<'db>, offsets: &[u32]) -> Vec<Field> {
        let fields = class.fields.iter().zip(offsets);
        fields
            .map(|(field, offset)| Field {
                name: field.name.clone(),
                offset: *offset,
                ty: self.ty(&field.ty),
                required: field.default.is_none(),
            })
            .collect()
    }
}
