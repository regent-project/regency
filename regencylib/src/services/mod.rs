//! Configuration types of every service (D15 files, D21 central documents),
//! shared so that api can validate a central configuration document
//! against the service's own type.

pub mod agent_gateway;
pub mod api;
pub mod notifier;
pub mod recorder;
pub mod runner;
pub mod scheduler;
pub mod sourcesync;
