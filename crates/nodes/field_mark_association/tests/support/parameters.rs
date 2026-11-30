use std::sync::LazyLock;

use super::{FieldMarkAssociationParameters, GlobalLocalizerParameters};

static DEPLOYED: LazyLock<FieldMarkAssociationParameters> = LazyLock::new(|| {
    json5::from_str(include_str!(
        "../../../../../etc/parameters/base/field_mark_association.json5"
    ))
    .unwrap()
});

pub(super) fn parameters() -> FieldMarkAssociationParameters {
    DEPLOYED.clone()
}

pub(super) fn global_config() -> GlobalLocalizerParameters {
    DEPLOYED.global_localizer
}
