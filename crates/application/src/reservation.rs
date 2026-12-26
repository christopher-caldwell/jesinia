//! Dictation's claim on the speech engine while background meeting work runs.
use super::*;

/// Held for as long as the claim lasts; dropping it ends the claim.
pub trait ReservationGuard: Send {}
#[async_trait]
pub trait EngineReservation: Send + Sync {
    /// Asks background work to leave the engine free. Does not wait for it to do so.
    async fn reserve(&self) -> Result<Box<dyn ReservationGuard>, CapabilityError>;
}
