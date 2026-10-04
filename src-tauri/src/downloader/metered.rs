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
    pub const fn is_metered(self) -> bool {
        matches!(self, Self::Fixed | Self::Variable | Self::Roaming)
    }
}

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

#[cfg(not(target_os = "windows"))]
pub fn detect_network_cost() -> NetworkCostKind {
    NetworkCostKind::Unknown
}
