use metor_db::ComponentSchema;
use metor_lang::manifest::Type;
use metor_proto::types::PrimType;

/// A type that a component can have, and so an expression's input or result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ty {
    pub prim: PrimType,
    /// Empty for one value.
    pub shape: Vec<usize>,
}

impl Ty {
    pub const F64: Ty = Ty::scalar(PrimType::F64);
    pub const BOOL: Ty = Ty::scalar(PrimType::Bool);

    const fn scalar(prim: PrimType) -> Self {
        Ty {
            prim,
            shape: Vec::new(),
        }
    }

    /// What an expression sees a component as, if it can read it.
    ///
    /// Every number is an `f64`, whatever it is on the wire, so that one
    /// expression can span a float sensor and an integer counter without a
    /// conversion. A flag stays a `bool`, because a flag that reads as a
    /// number is worse to write conditions with.
    pub fn of_component(prim: PrimType, dim: &[usize]) -> Option<Self> {
        let prim = match prim {
            PrimType::Bool if dim.is_empty() => PrimType::Bool,
            PrimType::Bool => return None,
            _ => PrimType::F64,
        };
        let shape = dim.to_vec();
        (!shape.contains(&0)).then_some(Ty { prim, shape })
    }

    /// The type of what an expression computes, if a component can hold it.
    pub(super) fn of_result(ty: &Type) -> Option<Self> {
        Some(match ty {
            Type::Bool => Ty::BOOL,
            Type::Scalar(name) => Ty::scalar(prim(name)?),
            Type::Tensor { element, shape } => Ty {
                prim: prim(element)?,
                shape: shape.iter().map(|len| *len as usize).collect(),
            },
            Type::Array { element, len } => {
                let mut ty = Ty::of_result(element)?;
                ty.shape.insert(0, *len as usize);
                ty
            }
            _ => return None,
        })
    }

    pub fn is_scalar(&self) -> bool {
        self.shape.is_empty()
    }

    /// The component that a value of this type publishes as.
    pub fn schema(&self) -> ComponentSchema {
        ComponentSchema::new(self.prim, self.shape.as_slice())
    }

    /// As metor-lang source.
    pub(super) fn source(&self) -> String {
        self.spell(|len| format!("Literal[{len}]"))
    }

    fn spell(&self, dim: impl Fn(&usize) -> String) -> String {
        let prim = self.prim.to_string();
        if self.is_scalar() {
            return prim;
        }
        let dims: Vec<_> = self.shape.iter().map(dim).collect();
        format!("Array[{prim}, {}]", dims.join(", "))
    }
}

/// Without the `Literal`s that the source needs.
impl std::fmt::Display for Ty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.spell(usize::to_string))
    }
}

fn prim(name: &str) -> Option<PrimType> {
    Some(match name {
        "u8" => PrimType::U8,
        "u16" => PrimType::U16,
        "u32" | "usize" => PrimType::U32,
        "u64" => PrimType::U64,
        "i8" => PrimType::I8,
        "i16" => PrimType::I16,
        "i32" => PrimType::I32,
        // Microseconds, for the last two.
        "i64" | "Timestamp" | "Duration" => PrimType::I64,
        "f32" => PrimType::F32,
        "f64" => PrimType::F64,
        _ => return None,
    })
}
