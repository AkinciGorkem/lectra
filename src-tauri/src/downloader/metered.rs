#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkCostKind {
    Unrestricted,
    Fixed,
    Variable,
    Roaming,
    Unknown,
    Offline,
}

impl NetworkCostKind {
    #[must_use]
    pub const fn is_metered(self) -> bool {
        matches!(self, Self::Fixed | Self::Variable | Self::Roaming)
    }
}

#[must_use]
#[cfg(target_os = "windows")]
pub fn detect_network_cost() -> NetworkCostKind {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};

    let profile = match NetworkInformation::GetInternetConnectionProfile() {
        Ok(profile) => profile,
        // WinRT returns a null COM interface with S_OK when no internet profile exists.
        Err(err) if err.code().is_ok() => return NetworkCostKind::Offline,
        Err(_) => return NetworkCostKind::Unknown,
    };

    let Ok(cost) = profile.GetConnectionCost() else {
        return NetworkCostKind::Unknown;
    };

    if matches!(cost.Roaming(), Ok(true)) {
        return NetworkCostKind::Roaming;
    }

    match cost.NetworkCostType() {
        Ok(NetworkCostType::Unrestricted) => NetworkCostKind::Unrestricted,
        Ok(NetworkCostType::Fixed) => NetworkCostKind::Fixed,
        Ok(NetworkCostType::Variable) => NetworkCostKind::Variable,
        _ => NetworkCostKind::Unknown,
    }
}

#[must_use]
#[cfg(not(target_os = "windows"))]
pub fn detect_network_cost() -> NetworkCostKind {
    NetworkCostKind::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metered_classification_matches_network_cost_variants() {
        assert!(NetworkCostKind::Fixed.is_metered());
        assert!(NetworkCostKind::Variable.is_metered());
        assert!(NetworkCostKind::Roaming.is_metered());

        assert!(!NetworkCostKind::Unrestricted.is_metered());
        assert!(!NetworkCostKind::Unknown.is_metered());
        assert!(!NetworkCostKind::Offline.is_metered());
    }
}
