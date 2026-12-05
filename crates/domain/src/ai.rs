//! AI assistant topics (P5-02).
//!
//! The assistant runs on the customer's own model and keeps its key on the
//! device, so the server never sees a prompt or a key. Its only role is to
//! expose a context bundle per topic. Each topic reuses the read permission its
//! data already needs, so the assistant sits inside the same boundary as the
//! screens: a cashier may read sales context and is refused materials, because
//! the register already cannot read a material's cost.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::Permission;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AiTopic {
    Production,
    Materials,
    Sales,
    Purchasing,
}

impl AiTopic {
    pub const ALL: [AiTopic; 4] = [
        AiTopic::Production,
        AiTopic::Materials,
        AiTopic::Sales,
        AiTopic::Purchasing,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            AiTopic::Production => "production",
            AiTopic::Materials => "materials",
            AiTopic::Sales => "sales",
            AiTopic::Purchasing => "purchasing",
        }
    }

    /// The permission the topic's data already needs. No topic invents a
    /// permission: each one names the permission the screen showing the same
    /// data requires, so a bundle can never widen what a role may read.
    pub const fn required_permission(self) -> Permission {
        match self {
            AiTopic::Production => Permission::ProductionRead,
            AiTopic::Materials => Permission::MaterialRead,
            AiTopic::Sales => Permission::SalesRead,
            // The shopping list is a materials read: it prices stock and names
            // suppliers, neither of which a cashier may see.
            AiTopic::Purchasing => Permission::MaterialRead,
        }
    }
}

impl fmt::Display for AiTopic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseAiTopicError;

impl fmt::Display for ParseAiTopicError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("unknown topic")
    }
}

impl std::error::Error for ParseAiTopicError {}

impl FromStr for AiTopic {
    type Err = ParseAiTopicError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "production" => Ok(AiTopic::Production),
            "materials" => Ok(AiTopic::Materials),
            "sales" => Ok(AiTopic::Sales),
            "purchasing" => Ok(AiTopic::Purchasing),
            _ => Err(ParseAiTopicError),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_round_trip_through_text() {
        for topic in AiTopic::ALL {
            assert_eq!(topic.as_str().parse(), Ok(topic));
            assert_eq!(topic.to_string(), topic.as_str());
        }

        assert!("inventory".parse::<AiTopic>().is_err());
        assert!("".parse::<AiTopic>().is_err());
    }

    #[test]
    fn each_topic_reuses_an_existing_read_permission() {
        assert_eq!(
            AiTopic::Production.required_permission(),
            Permission::ProductionRead
        );
        assert_eq!(
            AiTopic::Materials.required_permission(),
            Permission::MaterialRead
        );
        assert_eq!(AiTopic::Sales.required_permission(), Permission::SalesRead);
        assert_eq!(
            AiTopic::Purchasing.required_permission(),
            Permission::MaterialRead
        );
    }

    #[test]
    fn cashier_reads_sales_and_nothing_else() {
        let cashier = crate::Role::Cashier;

        for topic in AiTopic::ALL {
            assert_eq!(
                cashier.can(topic.required_permission()),
                topic == AiTopic::Sales,
                "{} does not follow the cashier boundary",
                topic.as_str()
            );
        }
    }

    #[test]
    fn viewer_reads_every_topic() {
        let viewer = crate::Role::Viewer;

        for topic in AiTopic::ALL {
            assert!(
                viewer.can(topic.required_permission()),
                "viewer is missing {}",
                topic.as_str()
            );
        }
    }
}
