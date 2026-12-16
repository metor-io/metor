//! The `rf_arm` sequence.

use metor_fsw_3::{Output, Seq, SeqError, sequence};
use metor_sdr_contracts::RfEnable;

/// Keeps the RF on while it runs. Put it on a channel that starts stopped.
#[sequence]
pub async fn rf_arm(
    #[state] _state: &mut (),
    seq: &Seq,
    rf_enable: &mut Output<RfEnable>,
) -> Result<(), SeqError> {
    let session = seq.now().0;
    while !seq.aborted() {
        let _ = rf_enable.write(&RfEnable {
            timestamp: seq.now(),
            session,
        });
        seq.next_cycle().await;
    }
    Err(SeqError::Aborted)
}
