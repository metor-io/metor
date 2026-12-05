//! Record impls for the sequence messages from metor-proto-wkt.
//!
//! They are postcard records, so each gets the packet id the panel expects.

use metor_proto_wkt::{SequenceCommand, SequenceRegistry};

crate::record::postcard_record!(
    SequenceCommand,
    name = "sequence_command",
    max_len = 256,
    depth = 4,
);

crate::record::postcard_record!(
    SequenceRegistry,
    name = "sequence_registry",
    max_len = 16 * 1024,
);
