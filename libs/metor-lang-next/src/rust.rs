//! Writes the Rust module through which a crate calls machine code.
//!
//! It has a module for each of the program's, with the classes and functions that a host
//! needs of it. A class has the same layout in both languages, and the generated module
//! checks that when it is compiled.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

use salsa::Database;

use crate::db::{Def, DefKind, SourceFile, prelude};
use crate::host::{Entry, Role, Runs, defaults_type, host_params};
use crate::syntax::{Error, docstring};
use crate::types::{
    Bound, Float, Instance, Int, Mode, Ty, class, field_offset, signature, size, type_params,
};

/// Why there is no such module.
pub(crate) enum Mistake {
    /// A function takes or returns what Rust cannot have.
    Source(SourceFile, Error),
    /// Nothing that is exported has this type.
    Unused(String),
}

/// Writes functions that call `entries`. Each of `existing` is the full name of a class or
/// an enum, and the path of the Rust type to use for it.
pub(crate) fn rust<'db>(
    db: &'db dyn Database,
    entries: &[Entry<'db>],
    existing: &[(String, String)],
) -> Result<String, Mistake> {
    let mut writer = Writer {
        db,
        existing,
        seen: HashSet::new(),
        written: HashSet::new(),
        modules: BTreeMap::new(),
    };
    for entry in entries {
        let def = entry.def(db);
        let written = writer.function(entry, def);
        written.map_err(|reason| {
            Mistake::Source(def.file(db), Error::new(def.name_span(db), reason))
        })?;
    }
    let mut names = existing.iter().map(|(name, _)| name);
    if let Some(name) = names.find(|name| !writer.written.contains(*name)) {
        return Err(Mistake::Unused(name.clone()));
    }
    let mut text = String::from("// Made by metor-lang. Changes to this file will be lost.\n");
    for (name, items) in &writer.modules {
        let allow = "clippy::all, clippy::pedantic, dead_code, improper_ctypes, \
                     non_camel_case_types, non_snake_case, non_upper_case_globals, \
                     private_interfaces";
        let _ = write!(text, "\n#[allow({allow})]\npub mod {name} {{{items}}}\n");
    }
    Ok(text)
}

/// Says why Rust cannot have something.
type Written<T> = Result<T, String>;

struct Writer<'a, 'db> {
    db: &'db dyn Database,
    existing: &'a [(String, String)],
    /// The types that are declared, or need no declaration.
    seen: HashSet<Ty<'db>>,
    /// The full names of what is declared, or exists.
    written: HashSet<String>,
    /// The items of each module.
    modules: BTreeMap<String, String>,
}

impl<'db> Writer<'_, 'db> {
    fn add(&mut self, module: &str, item: &str) {
        let items = self.modules.entry(module.into()).or_default();
        items.push('\n');
        for line in item.lines() {
            let indent = if line.is_empty() { "" } else { "    " };
            let _ = writeln!(items, "{indent}{line}");
        }
    }

    /// Writes a function that calls an exported one.
    fn function(&mut self, entry: &Entry<'db>, def: Def<'db>) -> Written<()> {
        let db = self.db;
        let module = module_of(db, def);
        let is_body = matches!(entry.runs, Runs::Body(_));
        let (mut takes, mut declares, mut passes) = (String::new(), String::new(), String::new());
        let mut names: HashSet<String> = HashSet::new();
        for (i, (param, _)) in host_params(db, def).filter(|_| is_body).enumerate() {
            let name = ident(&param.name);
            let (ty, is_view) = self.param(param.ty, param.mode)?;
            let _ = write!(takes, ", {name}: {ty}");
            let (c, value) = match (is_view, &*ty) {
                (false, _) => (ty, name.clone()),
                (true, "&str") => (VIEW.into(), format!("{NEW_VIEW}({name}.as_bytes())")),
                (true, _) => (VIEW.into(), format!("{NEW_VIEW}({name})")),
            };
            let _ = write!(declares, ", a{i}: {c}");
            let _ = write!(passes, ", {value}");
            names.insert(name);
        }
        let result = match (entry.role, def.method(db)) {
            (Role::Defaults, _) if def.function(db).is_some() => {
                Some(self.defaults(entry, def, &module)?)
            }
            (Role::Defaults | Role::Constructor, None) => {
                Some(self.declared(Instance::new(db, def, Vec::new()).ty(db))?)
            }
            (Role::Constructor, Some((class, _))) => {
                Some(self.declared(Instance::new(db, class, Vec::new()).ty(db))?)
            }
            _ => match signature(db, def).returns {
                Ty::None => None,
                ty => Some(self.declared(ty)?),
            },
        };
        let free = |name: &str| match names.contains(name) {
            true => format!("{name}_"),
            false => name.into(),
        };
        let [cx, out, call] = ["cx", "out", "call"].map(free);
        let optional = result.as_deref().and_then(|ty| {
            let inside = ty.strip_prefix(OPTIONAL)?.strip_prefix('<')?;
            inside.strip_suffix('>')
        });
        let returns = match (optional, &result) {
            (Some(inside), _) => format!("::core::option::Option<{inside}>"),
            (None, Some(ty)) => ty.clone(),
            (None, None) => "()".into(),
        };
        let (name, symbol) = (ident(&entry.name), &entry.name);
        let into = if optional.is_some() { ".into()" } else { "" };
        let doc = match (entry.role, def.function(db)) {
            (Role::Function | Role::Constructor, Some(f)) => docs(&docstring(&f.body)),
            (Role::Defaults, Some(_)) => docs("The arguments that can be left out in a program."),
            _ => String::new(),
        };
        let mut item = format!(
            "{doc}pub fn {name}({cx}: &{CONTEXT}{takes}) -> ::core::result::Result<{returns}, {TRAP}> {{\n\
             \x20   unsafe extern \"C\" {{\n\
             \x20       #[link_name = \"{symbol}\"]\n"
        );
        let text = match &result {
            None => format!(
                "        fn {call}(cx: &{CONTEXT}{declares}) -> i32;\n    }}\n    \
                 // SAFETY: it was compiled with this module, and takes these.\n    \
                 {TRAP}::check(unsafe {{ {call}({cx}{passes}) }})\n}}\n"
            ),
            Some(ty) => format!(
                "        fn {call}(cx: &{CONTEXT}, out: *mut {ty}{declares}) -> i32;\n    }}\n    \
                 let mut {out} = ::core::mem::MaybeUninit::uninit();\n    \
                 // SAFETY: it was compiled with this module, and takes these.\n    \
                 {TRAP}::check(unsafe {{ {call}({cx}, {out}.as_mut_ptr(){passes}) }})?;\n    \
                 // SAFETY: it sets its result, as it did not stop early.\n    \
                 ::core::result::Result::Ok(unsafe {{ {out}.assume_init() }}{into})\n}}\n"
            ),
        };
        item.push_str(&text);
        self.add(&module, &item);
        Ok(())
    }

    /// How a parameter is written, and whether the function takes a view of it.
    fn param(&mut self, ty: Ty<'db>, mode: Mode) -> Written<(String, bool)> {
        let db = self.db;
        if let Ty::Slice(of) = ty {
            return Ok((format!("&[{}]", self.declared(of.of(db))?), true));
        }
        if matches!(ty, Ty::Class(of) if Some(of.def(db)) == prelude(db, "str")) {
            return Ok(("&str".into(), true));
        }
        let written = self.declared(ty.payload(db))?;
        let text = match (mode, ty) {
            (Mode::Change | Mode::Init, _) => format!("&mut {written}"),
            _ if ty.is_scalar() => written,
            (Mode::Read, Ty::Option(_)) => format!("::core::option::Option<&{written}>"),
            _ => format!("&{}", self.declared(ty)?),
        };
        Ok((text, false))
    }

    /// Declares a type with all that is in it, and returns how it is written.
    fn declared(&mut self, ty: Ty<'db>) -> Written<String> {
        self.declare(ty)?;
        self.write(ty)
    }

    fn declare(&mut self, ty: Ty<'db>) -> Written<()> {
        let db = self.db;
        if !self.seen.insert(ty) {
            return Ok(());
        }
        let of = match ty {
            Ty::Class(of) => of,
            Ty::Enum(def) => Instance::new(db, def, Vec::new()),
            _ => {
                let inside = ty.inside(db);
                let types = inside.iter().filter(|ty| !matches!(ty, Ty::Const(_)));
                types.copied().try_for_each(|ty| self.declare(ty))?;
                return match ty {
                    Ty::Union(_) => self.union(ty),
                    Ty::Tuple(_) => self.tuple(ty),
                    _ => Ok(()),
                };
            }
        };
        let def = of.def(db);
        if prelude(db, "MaybeUninit") == Some(def) {
            return of.types(db).iter().try_for_each(|ty| self.declare(*ty));
        }
        if !matches!(def.kind(db), DefKind::Class | DefKind::Enum) {
            return Err(format!("Rust has no name for a `{}`", ty.show(db)));
        }
        ty.fields(db).iter().try_for_each(|ty| self.declare(*ty))?;
        let (module, name) = (module_of(db, def), full_name(db, def));
        let exists = self.existing.iter().any(|(existing, _)| *existing == name);
        if self.written.insert(name) && !exists {
            let item = match ty {
                Ty::Enum(_) => self.enumeration(def),
                _ => self.class(def)?,
            };
            self.add(&module, &item);
        }
        let mut checks = self.size_check(ty)?;
        let (fields, path) = (&class(db, def).fields, self.write(ty)?);
        for (i, field) in fields.iter().enumerate() {
            let (name, offset) = (ident(&field.name), field_offset(db, ty, i));
            let _ = writeln!(
                checks,
                "const _: () = assert!(::core::mem::offset_of!({path}, {name}) == {offset});"
            );
        }
        for (member, value) in class(db, def).members.iter().filter(|_| exists) {
            let member = ident(member);
            let _ = writeln!(
                checks,
                "const _: () = assert!({path}::{member} as u64 == {value});"
            );
        }
        self.add(&module, &checks);
        Ok(())
    }

    /// Checks how large a type is in Rust.
    fn size_check(&self, ty: Ty<'db>) -> Written<String> {
        let (path, of) = (self.write(ty)?, size(self.db, ty));
        let (size, align) = (of.size, of.align);
        Ok(format!(
            "const _: () = assert!(::core::mem::size_of::<{path}>() == {size});\n\
             const _: () = assert!(::core::mem::align_of::<{path}>() == {align});\n"
        ))
    }

    fn enumeration(&self, def: Def<'db>) -> String {
        let of = class(self.db, def);
        let (doc, name, repr) = (
            class_docs(self.db, def),
            ident(def.name(self.db)),
            of.repr(),
        );
        let mut item = format!(
            "{doc}#[derive(Clone, Copy, Debug, PartialEq, Eq)]\n#[repr({})]\npub enum {name} {{\n",
            repr.name()
        );
        for (member, value) in &of.members {
            let _ = writeln!(item, "    {} = {value},", ident(member));
        }
        item + "}\n"
    }

    /// Writes a class once, whatever it has for its type parameters.
    fn class(&self, def: Def<'db>) -> Written<String> {
        let db = self.db;
        let (of, name) = (class(db, def), ident(def.name(db)));
        let (mut params, mut copied, mut args) = (Vec::new(), Vec::new(), Vec::new());
        let mut unused = Vec::new();
        for param in type_params(db, def) {
            let Ty::Param { of: written, .. } = param else {
                unreachable!("a class has nothing else there");
            };
            let name = ident(written.name(db));
            if let Bound::Const(ty) = written.bound(db) {
                let ty = match ty {
                    // Rust has no other type for a length.
                    Ty::Int(Int::U32) => "usize".into(),
                    Ty::Int(_) | Ty::Bool => ty.show(db),
                    _ => {
                        let class = def.name(db);
                        return Err(format!(
                            "Rust cannot have the enum `{name}` as a parameter of `{class}`"
                        ));
                    }
                };
                params.push(format!("const {name}: {ty}"));
                copied.push(format!("const {name}: {ty}"));
            } else {
                if !of.fields.iter().any(|field| mentions(db, field.ty, *param)) {
                    unused.push(name.clone());
                }
                params.push(name.clone());
                copied.push(format!("{name}: ::core::marker::Copy"));
            }
            args.push(name);
        }
        let [params, copied, args] = [params, copied, args].map(|all| match &*all {
            [] => String::new(),
            _ => format!("<{}>", all.join(", ")),
        });
        let doc = class_docs(db, def);
        let mut item = format!("{doc}#[derive(Debug)]\n#[repr(C)]\npub struct {name}{params} {{\n");
        for field in &of.fields {
            // The module that includes this can still give the class methods that use it.
            let is_private = field.name.starts_with('_');
            let access = if is_private { "pub(super)" } else { "pub" };
            let ty = self.write(field.ty)?;
            let _ = writeln!(item, "    {access} {}: {ty},", ident(&field.name));
        }
        if !unused.is_empty() {
            let unused = unused.join(", ");
            let _ = writeln!(
                item,
                "    pub unused_types: ::core::marker::PhantomData<({unused},)>,"
            );
        }
        item.push_str("}\n");
        if of.copy.is_some() {
            // `derive` would want the same of each field for any `T`.
            let _ = write!(
                item,
                "\nimpl{copied} ::core::marker::Copy for {name}{args} {{}}\n\n\
                 impl{copied} ::core::clone::Clone for {name}{args} {{\n\
                 \x20   fn clone(&self) -> Self {{\n        *self\n    }}\n}}\n"
            );
        }
        Ok(item)
    }

    fn union(&mut self, ty: Ty<'db>) -> Written<()> {
        let (db, name) = (self.db, union_name(self.db, ty));
        let copy = if ty.is_copy(db) { "Clone, Copy, " } else { "" };
        let mut item = format!(
            "/// `{}`\n#[derive({copy}Debug)]\n#[repr(C, u8)]\npub enum {name} {{\n",
            ty.show(db)
        );
        let mut names = HashSet::new();
        for of in ty.inside(db) {
            let name = plain_name(db, of);
            let _ = writeln!(item, "    {name}({}),", self.write(of)?);
            if !names.insert(name) {
                let ty = ty.show(db);
                return Err(format!("two classes in `{ty}` have one name in Rust"));
            }
        }
        item.push_str("}\n\n");
        item.push_str(&self.size_check(ty)?);
        self.add(&union_module(db, ty), &item);
        Ok(())
    }

    /// Declares the tuples of a length, for Rust leaves the layout of its own open.
    fn tuple(&mut self, ty: Ty<'db>) -> Written<()> {
        let count = ty.inside(self.db).len();
        if self.written.insert(format!("tuple {count}")) {
            let types: Vec<_> = (0..count).map(|i| format!("T{i}")).collect();
            let fields: Vec<_> = types.iter().map(|ty| format!("pub {ty}")).collect();
            let item = format!(
                "/// A tuple in a program.\n#[derive(Clone, Copy, Debug, PartialEq)]\n#[repr(C)]\n\
                 pub struct Tuple{count}<{}>({});\n",
                types.join(", "),
                fields.join(", ")
            );
            self.add("prelude", &item);
        }
        let checks = self.size_check(ty)?;
        self.add("prelude", &checks);
        Ok(())
    }

    /// Declares what has the defaults of a function.
    fn defaults(&mut self, entry: &Entry<'db>, def: Def<'db>, module: &str) -> Written<String> {
        let db = self.db;
        let ty = defaults_type(db, def).expect("the function has some");
        let words = entry.name.split('_').map(|word| {
            let (first, rest) = word.split_at(word.chars().next().map_or(0, char::len_utf8));
            first.to_uppercase() + rest
        });
        let name = words.collect::<String>();
        let path = format!("super::{module}::{name}");
        let params = signature(db, def).params.iter();
        let params = params.filter(|param| param.has_default);
        let mut item = format!("#[derive(Debug)]\n#[repr(C)]\npub struct {name} {{\n");
        let mut checks = String::new();
        for (i, param) in params.enumerate() {
            let (name, ty_name) = (ident(&param.name), self.declared(param.ty)?);
            let _ = writeln!(item, "    pub {name}: {ty_name},");
            let offset = field_offset(db, ty, i);
            let _ = writeln!(
                checks,
                "const _: () = assert!(::core::mem::offset_of!({path}, {name}) == {offset});"
            );
        }
        self.add(module, &format!("{item}}}\n\n{checks}"));
        Ok(path)
    }

    /// How Rust writes a type, from any of the modules.
    fn write(&self, ty: Ty<'db>) -> Written<String> {
        let db = self.db;
        let all = |types: &[Ty<'db>]| -> Written<String> {
            let types = types.iter().map(|ty| self.write(*ty));
            Ok(types.collect::<Written<Vec<_>>>()?.join(", "))
        };
        Ok(match ty {
            Ty::Int(_) | Ty::Float(Float::F32 | Float::F64) | Ty::Bool => ty.show(db),
            Ty::Param { of, .. } => ident(of.name(db)),
            Ty::Const(of) => match of.ty(db) {
                Ty::Bool => (of.value(db) != 0).to_string(),
                _ => of.value(db).to_string(),
            },
            Ty::Enum(def) => self.path(def),
            Ty::Class(of) if prelude(db, "MaybeUninit") == Some(of.def(db)) => {
                format!("::core::mem::MaybeUninit<{}>", all(of.types(db))?)
            }
            Ty::Class(of) => match of.types(db) {
                [] => self.path(of.def(db)),
                types => format!("{}<{}>", self.path(of.def(db)), all(types)?),
            },
            Ty::Option(of) => format!("{OPTIONAL}<{}>", self.write(of.of(db))?),
            Ty::Array(of) => {
                format!("[{}; {}]", self.write(of.of(db))?, self.write(of.len(db))?)
            }
            Ty::Tuple(of) => {
                let types = of.all(db);
                format!("super::prelude::Tuple{}<{}>", types.len(), all(types)?)
            }
            Ty::Union(of) => {
                if of.all(db).iter().any(|ty| has_param(db, *ty)) {
                    let ty = ty.show(db);
                    return Err(format!(
                        "Rust cannot have `{ty}`, as a generic class has it"
                    ));
                }
                format!("super::{}::{}", union_module(db, ty), union_name(db, ty))
            }
            Ty::Slice(_) => {
                return Err("Rust cannot have a class with a `Slice` in it yet".into());
            }
            Ty::None | Ty::Unknown { .. } | Ty::Error => unreachable!("no value has this type"),
        })
    }

    fn path(&self, def: Def<'db>) -> String {
        let name = full_name(self.db, def);
        let existing = self.existing.iter().find(|(existing, _)| *existing == name);
        match existing {
            Some((_, path)) => path.clone(),
            None => format!(
                "super::{}::{}",
                module_of(self.db, def),
                ident(def.name(self.db))
            ),
        }
    }
}

const CONTEXT: &str = "::metor_lang_std::Context";
const TRAP: &str = "::metor_lang_std::Trap";
const OPTIONAL: &str = "::metor_lang_std::Optional";
const VIEW: &str = "&::metor_lang_std::Slice";
const NEW_VIEW: &str = "&::metor_lang_std::Slice::new";

/// The name of a class with its module, as in `frames.Imu`.
fn full_name<'db>(db: &'db dyn Database, def: Def<'db>) -> String {
    format!("{}.{}", def.file(db).name(db), def.name(db))
}

fn module_of<'db>(db: &'db dyn Database, def: Def<'db>) -> String {
    ident(&def.file(db).name(db).replace('.', "_"))
}

/// A union has no name, so it is one of the module that has its first class.
fn union_module<'db>(db: &'db dyn Database, ty: Ty<'db>) -> String {
    match ty.inside(db).first() {
        Some(Ty::Class(of)) => module_of(db, of.def(db)),
        _ => unreachable!("a union has at least two classes"),
    }
}

/// `CircleOrSquare`, for a `Circle | Square`.
fn union_name<'db>(db: &'db dyn Database, ty: Ty<'db>) -> String {
    let names = ty.inside(db).into_iter().map(|ty| plain_name(db, ty));
    names.collect::<Vec<_>>().join("Or")
}

/// A class as one word: `Ring_f64_4`, for a `Ring[f64, Literal[4]]`.
fn plain_name<'db>(db: &'db dyn Database, ty: Ty<'db>) -> String {
    let shown = ty.show(db).replace("Literal[", "").replace('-', "minus_");
    let words = shown.split(|c: char| !c.is_alphanumeric() && c != '_');
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join("_")
}

fn has_param<'db>(db: &'db dyn Database, ty: Ty<'db>) -> bool {
    matches!(ty, Ty::Param { .. }) || ty.inside(db).iter().any(|ty| has_param(db, *ty))
}

fn mentions<'db>(db: &'db dyn Database, ty: Ty<'db>, param: Ty<'db>) -> bool {
    ty == param || ty.inside(db).iter().any(|ty| mentions(db, *ty, param))
}

fn class_docs<'db>(db: &'db dyn Database, def: Def<'db>) -> String {
    let body = def.tree(db).as_class_def_stmt().map(|class| &*class.body);
    docs(&docstring(body.unwrap_or_default()))
}

/// The lines of a docstring, without what Rust would take for a test.
fn docs(text: &str) -> String {
    let lines = text.lines().filter(|line| !line.starts_with("```"));
    lines.map(|line| format!("/// {line}\n")).collect()
}

/// A name as Rust writes it, if it means something else there.
fn ident(name: &str) -> String {
    match name {
        "_" | "self" | "Self" | "super" | "crate" => format!("{name}_"),
        "abstract" | "as" | "async" | "await" | "become" | "box" | "break" | "const"
        | "continue" | "do" | "dyn" | "else" | "enum" | "extern" | "false" | "final" | "fn"
        | "for" | "gen" | "if" | "impl" | "in" | "let" | "loop" | "macro" | "match" | "mod"
        | "move" | "mut" | "override" | "priv" | "pub" | "ref" | "return" | "static" | "struct"
        | "trait" | "true" | "try" | "type" | "typeof" | "unsafe" | "unsized" | "use"
        | "virtual" | "where" | "while" | "yield" => format!("r#{name}"),
        _ => name.into(),
    }
}
