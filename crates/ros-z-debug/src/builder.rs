use crate::ObservationPolicy;
use ros_z::{
    entity::EndpointEntity,
    node::Node,
    qos::{QosDurability, QosProfile},
};

pub(crate) fn subscriber_qos(node: &Node, topic: &str, policy: ObservationPolicy) -> QosProfile {
    policy.subscriber_qos().unwrap_or_else(|| QosProfile {
        durability: inferred_durability(node.graph().lock().publishers_on(topic)),
        ..Default::default()
    })
}

fn inferred_durability<'a>(publishers: impl Iterator<Item = &'a EndpointEntity>) -> QosDurability {
    let mut durability = QosDurability::Volatile;
    for publisher in publishers {
        if !QosProfile::try_from(publisher.qos)
            .is_ok_and(|qos| qos.durability == QosDurability::TransientLocal)
        {
            return QosDurability::Volatile;
        }
        durability = QosDurability::TransientLocal;
    }
    durability
}
