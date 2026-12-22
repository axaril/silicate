use crate::ArchiveReader;
use crate::error::SilicaError;
use crate::params::LoadParams;
use crate::types::{group::SilicaGroup, layer::SilicaLayer};

#[derive(Debug, Clone, PartialEq)]
pub enum SilicaHierarchy {
    Layer(SilicaLayer),
    Group(SilicaGroup),
}

impl SilicaHierarchy {
    pub fn layer_count(&self, include_groups: bool) -> u32 {
        match self {
            SilicaHierarchy::Layer(layer) => 1 + if layer.mask.is_some() { 1 } else { 0 },
            SilicaHierarchy::Group(silica_group) => silica_group.layer_count(include_groups),
        }
    }

    pub(crate) fn load<'a, R: ArchiveReader>(
        info: silica::SilicaHierarchy,
        params: &'a LoadParams<'a, R>,
    ) -> Result<SilicaHierarchy, SilicaError> {
        Ok(match info {
            silica::SilicaHierarchy::Layer(layer) => {
                SilicaHierarchy::Layer(SilicaLayer::load(layer, params, false)?)
            }
            silica::SilicaHierarchy::Group(group) => {
                SilicaHierarchy::Group(SilicaGroup::load(group, params)?)
            }
        })
    }
}
