//! Describes functions, classes, and log sites for the manifest.

use std::collections::HashMap;

use salsa::Database;

use crate::compiler::{format_file_name, line_col};
use crate::db::{Def, GenericArg, Instance, export};
use crate::lower::{default_layout, lower};
use crate::manifest::{
    self, ClassArg, Field, Function, Location, LogSite, Memory, MemoryPart, MemoryValue, Param,
    Type,
};
use crate::mir::Site;
use crate::node;
use crate::syntax::{Head, Span};
use crate::types::{
    Class, Mode, Size, Ty, bases, class, enumeration, init, is_quat, layout, signature, size,
    struct_layout, union_tag,
};

fn location<'db>(db: &'db dyn Database, def: Def<'db>, span: Span) -> Location {
    let file = def.file(db);
    let offset = def.start(db).saturating_add(span.start);
    let (line, column) = line_col(file.text(db), offset);
    Location {
        file: format_file_name(file.name(db)),
        line,
        column,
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
    let described_params = describe_params(db, instance).zip(offsets);
    Function {
        name: def.name(db).into(),
        tag: export(db, def).as_ref().and_then(|e| e.tag.clone()),
        doc: def.doc(db).into(),
        at: location(db, def, def.name_span(db)),
        params: described_params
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
        memory: node::takes_memory(db, def).then(|| memory(db, instance)),
    }
}

fn memory<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Memory {
    let Size { size, align } = node::extent(db, instance).size;
    Memory {
        size,
        align,
        constructor: format!("{}.memory", instance.def(db).name(db)),
        parts: memory_parts(db, instance, 0),
    }
}

/// Describes the memory of `instance` that starts at `base`.
fn memory_parts<'db>(db: &'db dyn Database, instance: Instance<'db>, base: u32) -> Vec<MemoryPart> {
    // How many calls of each function there were, and where the last one is.
    let mut calls: HashMap<&str, (u32, Span)> = HashMap::new();
    let slots = lower(db, instance).slots.iter();
    slots
        .map(|slot| {
            let callee = slot.callee.def(db).name(db);
            let (index, last) = calls.entry(callee).or_insert((0, slot.span));
            if *last != slot.span {
                (*index, *last) = (*index + 1, slot.span);
            }
            let name = format!("{callee}_{index}");
            let offset = base + slot.offset;
            let (name, value) = match slot.param {
                Some(param) => {
                    let param = &signature(db, slot.callee).params[param];
                    let value = MemoryValue::Type(ty(db, &param.ty));
                    (format!("{name}.{}", param.name), value)
                }
                None => {
                    let parts = memory_parts(db, slot.callee, offset);
                    (name, MemoryValue::Parts(parts))
                }
            };
            MemoryPart {
                name,
                at: location(db, instance.def(db), slot.span),
                offset,
                value,
            }
        })
        .collect()
}

/// Describes how a host makes a class, if it can.
pub(crate) fn constructor<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<Function> {
    let def = instance.def(db);
    let Type::Class(described) = ty(db, &Ty::Struct(instance)) else {
        return None;
    };
    let name = described.constructor();
    if let Some(init_fn) = init(db, instance) {
        return Some(Function {
            name,
            ..function(db, init_fn)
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
        memory: None,
    })
}

/// Describes parameters, without their defaults.
fn describe_params<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
) -> impl Iterator<Item = Param> {
    let def = instance.def(db);
    let params = &signature(db, instance).params;
    let is_node = node::is_node(db, def);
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
            remembered: is_node && param.mode == Mode::Mut && param.default.is_some(),
        }
    })
}

fn size_of<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Size {
    size(db, ty).unwrap_or(Size::ZERO)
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
            Ty::Struct(instance) if is_quat(db, *instance) => Type::Tensor {
                element: "f64".into(),
                shape: vec![4],
            },
            Ty::Enum(def) => {
                let enum_def = enumeration(db, *def);
                Type::Enum {
                    size: enum_def.repr().bits() / 8,
                    members: enum_def
                        .members
                        .iter()
                        .map(|(name, value)| (name.clone(), *value as u64))
                        .collect(),
                }
            }
            Ty::Struct(instance) if self.inside.contains(instance) => {
                Type::Named(full_name(db, instance.def(db)))
            }
            Ty::Struct(instance) => {
                self.inside.push(*instance);
                let described = self.class(*instance);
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
            Ty::Int(_) | Ty::Float(_) | Ty::Timestamp | Ty::Param(_) | Ty::Error => {
                Type::Scalar(ty.display(db))
            }
        }
    }

    fn class(&mut self, instance: Instance<'db>) -> manifest::Class {
        let db = self.db;
        let class_def = class(db, instance);
        let class_layout = layout(db, instance);
        let base_names = bases(db, instance)
            .skip(1)
            .map(|base| Ty::Struct(base).qualified_name(db));
        let args = instance.args(db).iter().map(|arg| match arg {
            GenericArg::Type(ty) => ClassArg::Type(self.ty(ty)),
            GenericArg::Size(size) => ClassArg::Size(size.known().unwrap_or(1)),
        });
        manifest::Class {
            name: full_name(db, instance.def(db)),
            full_name: Ty::Struct(instance).qualified_name(db),
            args: args.collect(),
            bases: base_names.collect(),
            size: class_layout.size.size,
            align: class_layout.size.align,
            fields: self.fields(class_def, &class_layout.offsets),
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
