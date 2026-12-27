//! Any opened pack, and how a table gets its systems.

use std::sync::Arc;

use crate::coordinator::{BuildError, MakeError, Step, SystemTable, TableEntry};
use crate::def::{DefCx, DefError};
use crate::io::IoState;
use crate::pack::def::{Instance, PackDef, PackSystemDef};
use crate::system::SystemDef;
use crate::wasm::{LangPack, WasmPack};

use super::{DlPack, InstanceRings, PackError, PackKind, pack};

/// An opened pack of either kind.
#[derive(Debug)]
pub enum Pack {
    Dl(DlPack),
    Wasm(WasmPack),
    Lang(LangPack),
}

impl Pack {
    /// Opens a pack artifact at `path` according to `kind`.
    ///
    /// # Safety
    /// When `kind` is [`PackKind::Dylib`], `path` must point to a trusted
    /// shared library built for this ABI.
    pub(crate) unsafe fn open(path: &std::path::Path, kind: PackKind) -> Result<Self, PackError> {
        match kind {
            // SAFETY: caller's contract.
            PackKind::Dylib => unsafe {
                pack::resident_library(path).and_then(|library| Self::from_library(library))
            },
            PackKind::Wasm(limits) => {
                let bytes = std::fs::read(path).map_err(PackError::Read)?;
                Self::open_module(&bytes, &limits)
            }
        }
    }

    /// Opens a loaded library, of whichever kind it is.
    ///
    /// # Safety
    ///
    /// As for [`DlPack::open`].
    unsafe fn from_library(library: Arc<libloading::Library>) -> Result<Self, PackError> {
        // SAFETY: caller's contract.
        match unsafe { LangPack::from_library(&library) } {
            Some(pack) => pack.map(Pack::Lang),
            // SAFETY: caller's contract.
            None => unsafe { DlPack::from_library(library) }.map(Pack::Dl),
        }
    }

    /// Returns the descriptor this pack exported.
    pub fn descriptor(&self) -> &PackDef {
        match self {
            Pack::Dl(pack) => pack.descriptor(),
            Pack::Wasm(pack) => pack.descriptor(),
            Pack::Lang(pack) => pack.descriptor(),
        }
    }

    /// Returns the definition of type `ty` for one instance's config.
    pub fn def(&self, ty: &str, cx: &DefCx<'_>) -> Result<SystemDef, DefError> {
        match self {
            Pack::Dl(pack) => pack.def(ty, cx),
            Pack::Wasm(pack) => pack.def(ty, cx),
            Pack::Lang(pack) => pack.def(ty, cx),
        }
    }

    /// Creates one instance of type `ty` on the given rings.
    ///
    /// A system with a `Cap` shares its IO region with the host: on its first
    /// make the pack lays one out and the host's member adopts it; a remake
    /// is given the member's region. The host never rewinds it.
    pub fn create(
        &self,
        ty: &str,
        params: &serde_json::Value,
        instance: &Instance,
        rings: InstanceRings<'_>,
        io: &mut IoState,
    ) -> Result<Box<dyn Step>, MakeError> {
        match self {
            Pack::Dl(pack) => Ok(Box::new(pack.create(ty, params, instance, rings, io)?)),
            Pack::Wasm(pack) => Ok(Box::new(pack.create(ty, params, instance, rings, io)?)),
            Pack::Lang(pack) => pack.create(ty, params, instance, rings),
        }
    }
}

impl SystemTable {
    /// Registers every system in `pack` under the name `"{id}.{ty}"`, in order.
    ///
    /// Stops at the first conflict. Systems registered before the conflict stay
    /// in the table.
    pub fn register_pack(&mut self, id: &str, pack: Arc<Pack>) -> Result<(), BuildError> {
        for system in &pack.descriptor().systems {
            let entry = TableEntry::from_pack(&pack, system);
            self.insert(&format!("{id}.{}", system.ty), entry)?;
        }
        Ok(())
    }
}

impl TableEntry {
    /// The table entry for one system that `pack` exports.
    ///
    /// The entry keeps `pack` open for as long as it exists.
    fn from_pack(pack: &Arc<Pack>, system: &PackSystemDef) -> Self {
        let (def_pack, def_ty) = (pack.clone(), system.ty.clone());
        let (make_pack, make_ty) = (pack.clone(), system.ty.clone());
        Self {
            kind: system.kind,
            requires_channel: false,
            def: system.def.clone(),
            takes_inputs: system.takes_inputs,
            takes_outputs: system.takes_outputs,
            def_fn: Box::new(move |cx| def_pack.def(&def_ty, cx)),
            doc: system.doc.clone(),
            schema: system.params.clone(),
            make: Arc::new(move |cx| {
                let instance = Instance::from_make(&cx);
                let rings = InstanceRings {
                    inputs: &cx.inputs,
                    outputs: &cx.outputs,
                };
                make_pack.create(&make_ty, cx.params.0, &instance, rings, cx.io)
            }),
        }
    }
}
