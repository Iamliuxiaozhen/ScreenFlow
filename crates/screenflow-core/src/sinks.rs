//! Resolving configured device selectors against the live sink list.

use crate::config::DeviceMatch;
use crate::model::Sink;

/// Finds the sink a selector refers to. Sink names and ids change when the card profile
/// changes, so this must run against a fresh sink list every time and never be cached.
pub fn resolve_sink<'a>(m: &DeviceMatch, sinks: &'a [Sink]) -> Option<&'a Sink> {
    if let Some(name) = &m.sink_name {
        return sinks.iter().find(|s| &s.name == name);
    }
    if let Some(product) = &m.product_name {
        let p = product.trim();
        return sinks.iter().find(|s| {
            s.product_name
                .as_deref()
                .map(|x| x.trim().eq_ignore_ascii_case(p))
                .unwrap_or(false)
                || s.nick.trim().eq_ignore_ascii_case(p)
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sinks() -> Vec<Sink> {
        vec![
            Sink {
                name: "alsa_output.pci-0000_00_1f.3.analog-stereo".into(),
                description: "Built-in Audio".into(),
                nick: "ALC285 Analog".into(),
                product_name: None,
            },
            Sink {
                name: "alsa_output.pci-0000_01_00.1.hdmi-stereo".into(),
                description: "TU104 HD Audio Controller".into(),
                nick: "HDMI TO USB".into(),
                product_name: Some("HDMI TO USB".into()),
            },
        ]
    }

    #[test]
    fn by_product_name_case_insensitive() {
        let m = DeviceMatch {
            product_name: Some("hdmi to usb".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_sink(&m, &sinks()).unwrap().name,
            "alsa_output.pci-0000_01_00.1.hdmi-stereo"
        );
    }

    #[test]
    fn by_nick_when_port_has_no_product() {
        let m = DeviceMatch {
            product_name: Some("ALC285 Analog".into()),
            ..Default::default()
        };
        assert!(resolve_sink(&m, &sinks()).unwrap().name.contains("analog"));
    }

    #[test]
    fn by_sink_name_and_missing() {
        let m = DeviceMatch {
            sink_name: Some("alsa_output.pci-0000_01_00.1.hdmi-stereo".into()),
            ..Default::default()
        };
        assert!(resolve_sink(&m, &sinks()).is_some());
        let gone = DeviceMatch {
            sink_name: Some("alsa_output.pci-0000_01_00.1.hdmi-stereo-extra1".into()),
            ..Default::default()
        };
        assert!(resolve_sink(&gone, &sinks()).is_none());
        assert!(resolve_sink(&DeviceMatch::default(), &sinks()).is_none());
    }

    #[test]
    fn disappears_with_the_profile() {
        // Mi Monitor has no sink while the capture-card profile is active.
        let m = DeviceMatch {
            product_name: Some("Mi Monitor".into()),
            ..Default::default()
        };
        assert!(resolve_sink(&m, &sinks()).is_none());
    }
}
