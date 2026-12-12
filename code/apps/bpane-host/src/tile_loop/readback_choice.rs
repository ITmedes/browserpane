use crate::capture::region::PixelRect;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReadbackChoice {
    #[default]
    Disabled,
    Forced,
    NoHistory,
    UnknownDamage,
    InvalidDamage,
    BroadDamage,
    Regional(PixelRect),
}

impl ReadbackChoice {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Forced => "forced",
            Self::NoHistory => "no_history",
            Self::UnknownDamage => "unknown_damage",
            Self::InvalidDamage => "invalid_damage",
            Self::BroadDamage => "broad_damage",
            Self::Regional(_) => "regional",
        }
    }

    pub fn region(self) -> Option<PixelRect> {
        match self {
            Self::Regional(region) => Some(region),
            _ => None,
        }
    }
}
