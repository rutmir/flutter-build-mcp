//! Parsers for Flutter's machine-readable output formats.
//!
//! - `build`: `flutter build <target> --machine` emits a JSON event
//!   stream with build progress and diagnostic events.
//! - `test`: `flutter test --reporter=json` emits one JSON event per
//!   test lifecycle transition.
//! - `analyze`: `flutter analyze --machine` emits a single batch of
//!   diagnostics in a stable format.

pub mod analyze;
pub mod build;
pub mod doctor;
pub mod pub_get;
pub mod test;
