use crate::{ArchiveReader, error::SilicaError, params::LoadParams, types::hierarchy::SilicaHierarchy};
use rayon::{iter::ParallelDrainRange, prelude::ParallelIterator};

#[derive(Debug, Clone, PartialEq)]
pub struct SilicaGroup {
    info: silica::SilicaGroup,
    pub children: Vec<SilicaHierarchy>,
    pub id: u32,
}

impl std::ops::Deref for SilicaGroup {
    type Target = silica::SilicaGroup;

    fn deref(&self) -> &Self::Target {
        &self.info
    }
}

impl std::ops::DerefMut for SilicaGroup {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.info
    }
}

impl SilicaGroup {
    pub fn layer_count(&self, include_groups: bool) -> u32 {
        self.children
            .iter()
            .map(|hier| hier.layer_count(include_groups))
            .sum::<u32>()
            + u32::from(include_groups)
    }

    pub(crate) fn load<'a, R: ArchiveReader>(
        mut info: silica::SilicaGroup,
        params: &'a LoadParams<'a, R>,
    ) -> Result<SilicaGroup, SilicaError> {
        Ok(SilicaGroup {
            children: info
                .children
                .par_drain(..)
                .map(|ir| SilicaHierarchy::load(ir, params))
                .collect::<Result<Vec<_>, _>>()?,
            info,
            id: params.allocate_layer_id(),
        })
    }
}
