pub mod core;
pub mod ui;
/// FalconGit's Git engine, copied as it is (scripts/sync-falcongit.sh updates it): nothing in
/// it is edited here, and what NextIDE does not use yet is not a warning.
#[allow(dead_code, unused_imports, unused_variables, clippy::all)]
pub mod git;
