//! Describes functions and types for a host.

use std::collections::HashMap;

use salsa::Database;

use crate::db::{Def, SourceFile, export, line_column, prelude};
use crate::host::{Entry, Role, Runs, defaults_type, host_params};
use crate::manifest::{
    Arg, By, Class, Field, Function, Kind, Location, Manifest, Param, Type, TypeId, VERSION,
};
use crate::syntax::{Span, docstring};
use crate::types::{Instance, Mode, Ty, class, field_offset, signature, size, tag_offset};

/// Describes what a module exports.
pub(crate) fn describe<'db>(db: &'db dyn Database, entries: &[Entry<'db>]) -> Manifest {
    let mut types = Types {
        db,
        all: Vec::new(),
        ids: HashMap::new(),
    };
    let functions = types.functions(entries, Role::Function);
    let constructors = types.functions(entries, Role::Constructor);
    Manifest {
        version: VERSION,
        functions,
        constructors,
        types: types.all,
    }
}

struct Types<'db> {
    db: &'db dyn Database,
    all: Vec<Type>,
    ids: HashMap<Ty<'db>, TypeId>,
}

impl<'db> Types<'db> {
    fn functions(&mut self, entries: &[Entry<'db>], role: Role) -> Vec<Function> {
        let entries = entries.iter().filter(|entry| entry.role == role);
        entries.map(|entry| self.function(entry)).collect()
    }

    fn function(&mut self, entry: &Entry<'db>) -> Function {
        let db = self.db;
        let def = match entry.runs {
            Runs::Body(instance) => instance.def(db),
            // It makes a class out of only defaults.
            Runs::Defaults(def) => def,
        };
        let file = def.file(db);
        let params = host_params(db, def).map(|(param, span)| Param {
            name: param.name.to_string(),
            at: location(db, file, span),
            positional_only: param.positional_only,
            keyword_only: param.keyword_only,
            ty: self.id(param.ty),
            by: match (param.mode, param.ty) {
                (Mode::Change | Mode::Init, _) => By::Mut,
                (_, ty) if ty.is_scalar() => By::Value,
                (Mode::Read, Ty::Option(_)) => By::RefOrNull,
                _ => By::Ref,
            },
        });
        let params = params.collect();
        let returns = match (entry.role, def.method(db)) {
            (Role::Constructor, Some((class, _))) => Instance::new(db, class, Vec::new()).ty(db),
            (Role::Constructor, None) => Instance::new(db, def, Vec::new()).ty(db),
            _ => signature(db, def).returns,
        };
        Function {
            name: entry.name.clone(),
            tag: export(db, def)
                .as_ref()
                .and_then(|export| export.tag.clone()),
            doc: def
                .function(db)
                .map(|f| docstring(&f.body))
                .unwrap_or_default(),
            at: location(db, file, def.name_span(db)),
            params,
            defaults: def
                .function(db)
                .and_then(|_| self.defaults(def, &entry.name)),
            returns: (returns != Ty::None).then(|| self.id(returns)),
        }
    }

    /// Describes what has the defaults of a function, if it has any.
    fn defaults(&mut self, def: Def<'db>, name: &str) -> Option<TypeId> {
        let db = self.db;
        let ty = defaults_type(db, def)?;
        let params = signature(db, def).params.iter();
        let names = params.filter(|param| param.has_default);
        let names = names.map(|param| (param.name.to_string(), param.ty, true));
        let described = Type {
            name: format!("{name}_defaults"),
            size: size(db, ty).size,
            align: size(db, ty).align,
            kind: Kind::Class {
                class: None,
                fields: self.fields(ty, names.collect()),
            },
        };
        self.all.push(described);
        Some(TypeId(self.all.len() as u32 - 1))
    }

    /// Describes a type, unless that is done already.
    fn id(&mut self, ty: Ty<'db>) -> TypeId {
        if let Some(id) = self.ids.get(&ty) {
            return *id;
        }
        let of = size(self.db, ty);
        // It has its place before its parts do, as a slice in it can lead back here.
        let id = TypeId(self.all.len() as u32);
        self.ids.insert(ty, id);
        self.all.push(Type {
            name: ty.show(self.db),
            size: of.size,
            align: of.align,
            kind: Kind::Number,
        });
        self.all[id.0 as usize].kind = self.kind(ty);
        id
    }

    fn kind(&mut self, ty: Ty<'db>) -> Kind {
        let db = self.db;
        match ty {
            Ty::Int(_) | Ty::Float(_) => Kind::Number,
            Ty::Bool => Kind::Bool,
            Ty::Enum(def) => {
                let members = class(db, def).members.iter();
                let members = members.map(|(name, value)| (name.to_string(), *value as u64));
                Kind::Enum {
                    members: members.collect(),
                }
            }
            Ty::Class(of) => {
                let def = of.def(db);
                let class = class(db, def);
                let is_unset = prelude(db, "MaybeUninit") == Some(def);
                let written = class.fields.iter().filter(|_| !is_unset);
                let fields = written.zip(ty.fields(db));
                let fields =
                    fields.map(|(field, ty)| (field.name.to_string(), ty, field.has_default));
                let args = of.types(db).iter().map(|arg| match arg {
                    Ty::Const(constant) => Arg::Constant(constant.value(db)),
                    ty => Arg::Type(self.id(*ty)),
                });
                let protocols = class.protocols.iter();
                Kind::Class {
                    class: Some(Class {
                        name: full_name(db, def),
                        args: args.collect(),
                        protocols: protocols.map(|of| full_name(db, of.def(db))).collect(),
                    }),
                    fields: self.fields(ty, fields.collect()),
                }
            }
            Ty::Tuple(of) => {
                let all = of.all(db).iter().enumerate();
                let all = all.map(|(i, ty)| (i.to_string(), *ty, false));
                Kind::Class {
                    class: None,
                    fields: self.fields(ty, all.collect()),
                }
            }
            Ty::Array(of) => Kind::Array {
                element: self.id(of.of(db)),
                len: of.count(db).expect("no type parameter is left"),
            },
            Ty::Slice(of) => Kind::Slice {
                element: self.id(of.of(db)),
            },
            Ty::Option(of) => Kind::Option {
                inside: self.id(of.of(db)),
                tag: tag_offset(db, ty),
            },
            Ty::Union(of) => Kind::Union {
                members: of.all(db).iter().map(|ty| self.id(*ty)).collect(),
                tag: tag_offset(db, ty),
            },
            Ty::None | Ty::Param { .. } | Ty::Const(_) | Ty::Unknown { .. } | Ty::Error => {
                unreachable!("no value has this type")
            }
        }
    }

    /// Describes the fields of a type, given the name and type of each, and whether
    /// it has a default.
    fn fields(&mut self, of: Ty<'db>, fields: Vec<(String, Ty<'db>, bool)>) -> Vec<Field> {
        let fields = fields.into_iter().enumerate();
        fields
            .map(|(i, (name, ty, has_default))| Field {
                name,
                offset: field_offset(self.db, of, i),
                ty: self.id(ty),
                has_default,
            })
            .collect()
    }
}

/// The name of a class, with its module.
fn full_name<'db>(db: &'db dyn Database, def: Def<'db>) -> String {
    format!("{}.{}", def.file(db).name(db), def.name(db))
}

fn location(db: &dyn Database, file: SourceFile, span: Span) -> Location {
    let (line, column) = line_column(db, file, span.start().into());
    Location {
        file: file_name(file.name(db)),
        line,
        column,
    }
}

/// The name of a module's file, for messages.
fn file_name(module: &str) -> String {
    match module.ends_with(".py") {
        true => module.into(),
        false => format!("{module}.py"),
    }
}
