//! v1_21 dialect (being implemented).
use crate::WorldGenerator;
use anyhow::{bail, Result};
use mcap_core::DataPack;
use std::sync::Arc;

pub fn create(_pack: Arc<DataPack>, _seed: i64, _dimension: &str) -> Result<Arc<dyn WorldGenerator>> {
    bail!("v1_21 world generation not implemented yet")
}
