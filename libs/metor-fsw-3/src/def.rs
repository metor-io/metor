//! The config context a system uses to compute its [`SystemDef`](crate::SystemDef).
//!
//! Most systems declare fixed ports and ignore it. Systems whose ports come
//! from config, like links, read their ports from it.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use metor_proto::types::PACKET_HEADER_LEN;

use crate::coordinator::{OutputConfig, OutputSource};
use crate::record::{RecordSchema, RerootError};
use crate::system::PortDef;

/// The part of one instance's config a system sees when computing its ports.
#[derive(Debug)]
pub struct DefCx<'a> {
    /// The ID of the instance being defined.
    pub id: &'a str,
    /// The target's namespace.
    ///
    /// Every name the instance announces is prefixed with it.
    pub namespace: Option<&'a str>,
    /// The instance's connected inputs.
    ///
    /// Each entry pairs an input port name with the definition of the output
    /// that feeds it.
    pub inputs: &'a [(&'a str, &'a PortDef)],
    /// The output ports listed in the config, with the record each one carries.
    pub outputs: &'a [OutputConfig],
    /// Every record the system table knows about.
    pub records: &'a Records,
    /// The instance's params from the config.
    pub params: &'a serde_json::Value,
}

static NO_RECORDS: LazyLock<Records> = LazyLock::new(Records::default);
static NO_PARAMS: serde_json::Value = serde_json::Value::Null;

impl DefCx<'static> {
    /// Returns a context with nothing in it.
    ///
    /// A system's definition under this context is the one its descriptor
    /// carries.
    pub fn empty() -> Self {
        Self {
            id: "",
            namespace: None,
            inputs: &[],
            outputs: &[],
            records: &NO_RECORDS,
            params: &NO_PARAMS,
        }
    }
}

impl DefCx<'_> {
    /// Returns the path that port `port` announces its components under.
    ///
    /// The path is `{namespace}.{id}.{port}`, leaving out any part that is
    /// empty.
    pub fn port_path(&self, port: &str) -> String {
        Self::path(self.namespace, self.id, port)
    }

    /// Returns definitions for config inputs that no declared port claimed.
    ///
    /// Each port takes its name from the config and its record from its producer.
    pub fn dyn_input_defs(&self, declared: &[Cow<'static, str>]) -> Result<Vec<PortDef>, DefError> {
        let mut ports: Vec<PortDef> = Vec::new();
        for (name, producer) in self.inputs {
            if declared.iter().any(|taken| taken == name) {
                continue;
            }
            if ports.iter().any(|port| port.name == *name) {
                return Err(DefError::FanIn {
                    port: name.to_string(),
                });
            }
            ports.push(PortDef {
                name: name.to_string().into(),
                ..(*producer).clone()
            });
        }
        Ok(ports)
    }

    /// Returns definitions for config outputs that no declared port claimed.
    ///
    /// Each port's record comes from the record the config names, or from the
    /// definition the config gives.
    pub fn dyn_output_defs(
        &self,
        declared: &[Cow<'static, str>],
    ) -> Result<Vec<PortDef>, DefError> {
        self.outputs
            .iter()
            .filter(|output| !declared.iter().any(|taken| *taken == output.port))
            .map(|output| match &output.source {
                OutputSource::Record(record) => self.record_output(&output.port, record),
                OutputSource::Def(def) => Ok(PortDef {
                    name: output.port.clone().into(),
                    ..def.clone()
                }),
            })
            .collect()
    }

    /// Returns a definition for output `port` carrying `record`, with a frame
    /// re-rooted at the port's own path.
    fn record_output(&self, port: &str, record: &str) -> Result<PortDef, DefError> {
        let known = self
            .records
            .get(record)
            .ok_or_else(|| DefError::UnknownRecord {
                port: port.to_string(),
                record: record.to_string(),
            })?;
        let schema = known
            .schema
            .clone()
            .reroot(&known.name, &self.port_path(port))
            .map_err(|e| DefError::Reroot {
                port: port.to_string(),
                message: e.to_string(),
            })?;
        Ok(PortDef {
            name: port.to_string().into(),
            schema,
            ..known.clone()
        })
    }

    /// Returns `{namespace}.{id}.{port}`, leaving out any part that is empty.
    pub(crate) fn path(namespace: Option<&str>, id: &str, port: &str) -> String {
        [namespace.unwrap_or(""), id, port]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(".")
    }
}

/// An error from computing a system's ports from its config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum DefError {
    #[error("input `{port}` takes one producer")]
    FanIn { port: String },

    #[error("output `{port}` names record `{record}`, which no registered port declares")]
    UnknownRecord { port: String, record: String },

    #[error("the pack refused the definition: {message}")]
    Pack { message: String },

    #[error("slot: {message}")]
    Slot { message: String },

    #[error("the type sets an op budget but takes no `Cap`")]
    NoIo,

    #[error("an op budget of 0 runs no op")]
    NoOps,

    #[error("params: {message}")]
    Params { message: String },

    #[error("ports `{port}` and `{other}` carry tables with the same id")]
    TableIdCollision { port: String, other: String },

    #[error("ports `{port}` and `{other}` carry records with the same packet id")]
    RecordIdCollision { port: String, other: String },

    #[error(
        "port `{port}` carries records of up to {max_len} bytes, past a {conn_cap}-byte `conn_cap`; a `conn_cap` of {} fits them",
        conn_cap_for(*max_len)
    )]
    PortExceedsConnCap {
        port: String,
        max_len: usize,
        conn_cap: usize,
    },

    #[error("output `{port}` cannot carry its frame under its own path: {message}")]
    Reroot { port: String, message: String },

    #[error(
        "a port or parameter has an empty name; `flatten` belongs only on a field holding a `SystemParams` struct"
    )]
    EmptyName,

    #[error(
        "`Cap` parameter `{name}` sits under a field or an array; a `Cap` is a config keyword, so it must be a fn argument or a field of a struct passed as one"
    )]
    NestedCap { name: String },

    #[error("two `{kind}` parameters are named `{name}`")]
    DuplicateParam { kind: String, name: String },
}

/// The smallest whole-MiB `conn_cap` whose packets carry a `max_len`-byte
/// record.
fn conn_cap_for(max_len: usize) -> usize {
    const MIB: usize = 1 << 20;
    // A packet adds a 4-byte length prefix and a header to the record.
    let packet = max_len.saturating_add(4 + PACKET_HEADER_LEN);
    packet.div_ceil(MIB).saturating_mul(MIB)
}

/// Port definitions by record name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Records(HashMap<String, PortDef>);

impl Records {
    /// Collects the records that `ports` carry, keeping the first port of each
    /// record name.
    ///
    /// The system table refuses two ports that declare one record differently.
    pub fn from_port_defs<'a>(ports: impl Iterator<Item = &'a PortDef>) -> Self {
        let mut records = HashMap::new();
        for port in ports {
            records
                .entry(port.record.to_string())
                .or_insert_with(|| port.clone());
        }
        Self(records)
    }

    /// Returns a definition for a port called `port` that carries `record`.
    ///
    /// Fails if the record is unknown.
    pub fn port_def(&self, port: &str, record: &str) -> Result<PortDef, DefError> {
        let def = self.0.get(record).ok_or_else(|| DefError::UnknownRecord {
            port: port.to_string(),
            record: record.to_string(),
        })?;
        Ok(PortDef {
            name: port.to_string().into(),
            ..def.clone()
        })
    }

    /// Returns the definition of record `name`, rooted at its own port name.
    pub fn get(&self, name: &str) -> Option<&PortDef> {
        self.0.get(name)
    }

    /// Describes the message record `name` as a command a client sends.
    #[cfg(feature = "host")]
    pub fn msg_command(&self, name: &str) -> Result<metor_proto_wkt::CommandInfo, RecordError> {
        let def = self
            .0
            .get(name)
            .ok_or_else(|| RecordError::Unknown(name.to_string()))?;
        match def.schema {
            RecordSchema::Msg { .. } => Ok(def.schema.command(name)),
            RecordSchema::Frame { .. } => Err(RecordError::Frame(name.to_string())),
        }
    }

    /// Returns the schema of the frame record `name` with its components
    /// under `path`, as an output port at that path carries it.
    pub fn frame_at(&self, name: &str, path: &str) -> Result<RecordSchema, RecordError> {
        let def = self
            .0
            .get(name)
            .ok_or_else(|| RecordError::Unknown(name.to_string()))?;
        match def.schema {
            RecordSchema::Frame { .. } => def
                .schema
                .reroot(&def.name, path)
                .map_err(|error| RecordError::Reroot(name.to_string(), error)),
            RecordSchema::Msg { .. } => Err(RecordError::Msg(name.to_string())),
        }
    }
}

/// Why a record name does not resolve to the kind of record asked for.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    #[error("`{0}` names no record the host knows")]
    Unknown(String),
    #[error("`{0}` is a frame, not a message")]
    Frame(String),
    #[error("`{0}` is a message, not a frame")]
    Msg(String),
    #[error("frame `{0}` cannot move to its port's path: {1}")]
    Reroot(String, RerootError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RecordSchema;
    use crate::tests::utils::{Imu, ImuPair, Nav, Note};
    use crate::{Output, Record};

    #[test]
    fn test_port_path_skips_missing_parts() {
        assert_eq!(DefCx::empty().port_path("imu"), "imu");
        let named = DefCx {
            id: "plant",
            ..DefCx::empty()
        };
        assert_eq!(named.port_path("imu"), "plant.imu");
        let namespaced = DefCx {
            id: "plant",
            namespace: Some("cube_sat"),
            ..DefCx::empty()
        };
        assert_eq!(namespaced.port_path("imu"), "cube_sat.plant.imu");
    }

    #[test]
    fn test_record_port_lookup() {
        let records = Records::from_port_defs([Output::<Imu>::def(&DefCx::empty(), "imu")].iter());
        let port = records
            .port_def("plant.imu", Imu::NAME)
            .expect("known record");
        assert_eq!(port.name, "plant.imu");
        assert_eq!(port.id, Output::<Imu>::def(&DefCx::empty(), "imu").id);
    }

    #[test]
    fn test_unknown_record_error() {
        let records = Records::from_port_defs([Output::<Imu>::def(&DefCx::empty(), "imu")].iter());
        assert_eq!(
            records.port_def("out", Nav::NAME),
            Err(DefError::UnknownRecord {
                port: "out".into(),
                record: Nav::NAME.into(),
            })
        );
    }

    /// The first port of a record name wins.
    #[test]
    fn test_first_record_definition_wins() {
        let cx = DefCx::empty();
        let records = Records::from_port_defs(
            [
                Output::<Imu>::def(&cx, "imu"),
                Output::<ImuPair>::def(&cx, "imu"),
            ]
            .iter(),
        );
        let port = records.port_def("out", Imu::NAME).expect("known record");
        assert!(port.same_record(&Output::<Imu>::def(&cx, "imu")));
    }

    fn outputs(record: &str, ports: &[&str]) -> Vec<OutputConfig> {
        ports
            .iter()
            .map(|port| OutputConfig {
                port: port.to_string(),
                source: OutputSource::Record(record.to_string()),
            })
            .collect()
    }

    fn registry() -> Records {
        let cx = DefCx::empty();
        Records::from_port_defs(
            [
                Output::<Imu>::def(&cx, "imu"),
                Output::<Note>::def(&cx, "note"),
            ]
            .iter(),
        )
    }

    #[test]
    fn test_record_outputs_reroot_frames() {
        let records = registry();
        let listed = outputs(Imu::NAME, &["a", "b"]);
        let cx = DefCx {
            id: "mux",
            namespace: Some("ns"),
            outputs: &listed,
            records: &records,
            ..DefCx::empty()
        };
        let defs = cx.dyn_output_defs(&[]).expect("frames re-root");
        assert_eq!(defs[0].schema, Imu::schema_with_root("ns.mux.a"));
        assert_ne!(defs[0].schema.packet_id(), defs[1].schema.packet_id());
        assert_eq!(defs[0].layout, Imu::layout());
    }

    #[test]
    fn test_record_outputs_keep_messages() {
        let records = registry();
        let listed = outputs(Note::NAME, &["note"]);
        let cx = DefCx {
            id: "subscribe",
            outputs: &listed,
            records: &records,
            ..DefCx::empty()
        };
        let defs = cx.dyn_output_defs(&[]).expect("messages pass");
        assert_eq!(
            defs[0],
            records.port_def("note", Note::NAME).expect("known")
        );
    }

    #[test]
    fn test_record_output_reroot_error() {
        let mut imu = Output::<Imu>::def(&DefCx::empty(), "imu");
        if let RecordSchema::Frame { metadata, .. } = &mut imu.schema {
            metadata.clear();
        }
        let records = Records::from_port_defs([imu].iter());
        let listed = outputs(Imu::NAME, &["a"]);
        let cx = DefCx {
            id: "mux",
            outputs: &listed,
            records: &records,
            ..DefCx::empty()
        };
        assert!(matches!(
            cx.dyn_output_defs(&[]),
            Err(DefError::Reroot { port, .. }) if port == "a"
        ));
    }

    /// A frame placed at a path carries the schema an output port at that
    /// path does, so both sides of a link agree on its table.
    #[test]
    fn test_frame_at_matches_the_port_at_that_path() {
        let records = registry();
        let listed = outputs(Imu::NAME, &["imu"]);
        let cx = DefCx {
            id: "cmds",
            namespace: Some("sat"),
            outputs: &listed,
            records: &records,
            ..DefCx::empty()
        };
        let port = cx.dyn_output_defs(&[]).expect("frames re-root");
        let placed = records.frame_at(Imu::NAME, "sat.cmds.imu");
        assert_eq!(placed, Ok(port[0].schema.clone()));
        assert_eq!(
            records.frame_at(Note::NAME, "sat.cmds.note"),
            Err(RecordError::Msg(Note::NAME.into()))
        );
        assert_eq!(
            records.frame_at("nope", "sat.cmds.nope"),
            Err(RecordError::Unknown("nope".into()))
        );
    }

    #[test]
    fn test_frame_at_refuses_an_unnamed_frame() {
        let mut imu = Output::<Imu>::def(&DefCx::empty(), "imu");
        if let RecordSchema::Frame { metadata, .. } = &mut imu.schema {
            metadata.clear();
        }
        let records = Records::from_port_defs([imu].iter());
        assert!(matches!(
            records.frame_at(Imu::NAME, "a"),
            Err(RecordError::Reroot(name, RerootError::Unnamed(_))) if name == Imu::NAME
        ));
    }

    #[test]
    fn test_empty_context() {
        let cx = DefCx::empty();
        assert!(cx.inputs.is_empty() && cx.outputs.is_empty());
        assert!(cx.records.port_def("out", "imu").is_err());
    }
}
