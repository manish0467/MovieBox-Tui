//! Adaptive MovieBox link profiles for ISP- and region-based withholding.
//!
//! Some Indian ISPs (notably Jio) get 15-minute `/preview/` clips, withheld
//! resource links or outright refusals from the mobile API. Withholding the
//! client address and trying a handful of CloudFront viewer addresses in
//! countries where MovieBox serves full-length links recovers real streams.
//! The profile that answered is remembered; failed profiles cool down briefly.

use std::collections::HashMap;
use std::time::{Duration, Instant};

const COOLDOWN: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum LinkProfile {
    AddressWithheld,
    ViewerNl,
    ViewerDe,
    ViewerEs,
}

impl LinkProfile {
    pub(super) const ALL: [Self; 4] = [
        Self::AddressWithheld,
        Self::ViewerNl,
        Self::ViewerDe,
        Self::ViewerEs,
    ];

    /// The `CloudFront-Viewer-Address` to present, or `None` when the address
    /// is withheld altogether.
    pub(super) fn viewer_address(self) -> Option<String> {
        use rand::RngExt;
        let prefix = match self {
            Self::AddressWithheld => return None,
            Self::ViewerNl => "145.112.0",
            Self::ViewerDe => "53.128.0",
            Self::ViewerEs => "83.48.0",
        };
        let host = rand::rng().random_range(1..=254);
        Some(format!("{prefix}.{host}:443"))
    }
}

pub(super) struct ProfileState {
    preferred: LinkProfile,
    retry_at: HashMap<LinkProfile, Instant>,
}

impl Default for ProfileState {
    fn default() -> Self {
        Self {
            preferred: LinkProfile::AddressWithheld,
            retry_at: HashMap::new(),
        }
    }
}

impl ProfileState {
    pub(super) fn attempt_order(&self) -> Vec<LinkProfile> {
        let now = Instant::now();
        let mut order = vec![self.preferred];
        for profile in LinkProfile::ALL {
            if profile != self.preferred
                && self
                    .retry_at
                    .get(&profile)
                    .is_none_or(|until| now >= *until)
            {
                order.push(profile);
            }
        }
        order
    }

    /// Called when a profile answered successfully: make it preferred and take
    /// it out of cooldown.
    pub(super) fn record_links(&mut self, issuing: LinkProfile) {
        self.retry_at.remove(&issuing);
        self.preferred = issuing;
    }

    /// Called when a profile was refused or withheld links.
    pub(super) fn record_refusal(&mut self, profile: LinkProfile) {
        self.retry_at.insert(profile, Instant::now() + COOLDOWN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_profile_is_tried_first_and_refusals_cool_down() {
        let mut state = ProfileState::default();
        assert_eq!(state.attempt_order()[0], LinkProfile::AddressWithheld);
        assert_eq!(state.attempt_order().len(), 4);
        state.record_links(LinkProfile::ViewerNl);
        assert_eq!(state.attempt_order()[0], LinkProfile::ViewerNl);
        state.record_refusal(LinkProfile::ViewerDe);
        assert_eq!(
            state.attempt_order(),
            vec![
                LinkProfile::ViewerNl,
                LinkProfile::AddressWithheld,
                LinkProfile::ViewerEs,
            ]
        );
    }

    #[test]
    fn viewer_addresses_use_country_prefixes() {
        assert_eq!(LinkProfile::AddressWithheld.viewer_address(), None);
        for (profile, prefix) in [
            (LinkProfile::ViewerNl, "145.112.0."),
            (LinkProfile::ViewerDe, "53.128.0."),
            (LinkProfile::ViewerEs, "83.48.0."),
        ] {
            let address = profile.viewer_address().expect("viewer address");
            assert!(address.starts_with(prefix), "{address}");
            assert!(address.ends_with(":443"), "{address}");
        }
    }
}
