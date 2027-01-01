//! Builds the HomePod list shown in the panel from the HomePods found on the network.

use crate::protocol::mdns::{AirPlayDevice, ChannelMode, StreamMember};
use crate::t;
use std::collections::BTreeMap;

/// Both HomePods of each stereo pair made in the Home app (two HomePods with the same tight sync ID), leader first.
fn home_pairs(devices: &[AirPlayDevice]) -> Vec<[&AirPlayDevice; 2]> {
    let mut by_id: BTreeMap<&str, Vec<&AirPlayDevice>> = BTreeMap::new();
    for device in devices.iter().filter(|d| d.is_home_pod()) {
        if let Some(id) = &device.pair_id {
            by_id.entry(id).or_default().push(device);
        }
    }
    by_id
        .into_values()
        .filter_map(|mut pair| {
            pair.sort_by_key(|d| (!d.pair_leader, d.name.as_str()));
            pair.try_into().ok()
        })
        .collect()
}

/// HomePods that can be used for PodBridge's own left/right pair: those not already in a Home-app pair.
pub fn pairable_singles(devices: &[AirPlayDevice]) -> Vec<AirPlayDevice> {
    let paired: Vec<&str> = home_pairs(devices).iter().flatten().map(|d| d.id.as_str()).collect();
    let mut singles: Vec<_> =
        devices.iter().filter(|d| d.is_home_pod() && !paired.contains(&d.id.as_str())).cloned().collect();
    singles.sort_by(|a, b| a.name.cmp(&b.name));
    singles
}

fn group(id: String, name: String, members: [(&AirPlayDevice, ChannelMode); 2]) -> AirPlayDevice {
    let first = members[0].0;
    AirPlayDevice {
        id,
        name,
        model: first.model.clone(),
        address: first.address.clone(),
        port: first.port,
        members: members.map(|(device, channel)| StreamMember { device: device.clone(), channel }).into(),
        ..Default::default()
    }
}

/// - A stereo pair made in the Home app becomes one entry. Both get the full signal; how the pair splits left and right
///   is up to the HomePods.
/// - The left/right pair chosen in PodBridge becomes an extra entry that sends the left channel to one HomePod and the
///   right channel to the other. Its two HomePods stay in the list on their own as well.
pub fn build(devices: &[AirPlayDevice], left_id: Option<&str>, right_id: Option<&str>) -> Vec<AirPlayDevice> {
    let singles = pairable_singles(devices);
    let mut result: Vec<AirPlayDevice> = home_pairs(devices)
        .into_iter()
        .map(|[a, b]| {
            let name = a.pair_name.clone().unwrap_or_else(|| format!("{} + {}", a.name, b.name));
            let id = format!("pair:{}", a.pair_id.as_deref().unwrap_or_default());
            let label = t!("{name} (stereo pair)", "{name} (stereo çift)", "{name} (立體聲配對)");
            group(id, label, [(a, ChannelMode::Stereo), (b, ChannelMode::Stereo)])
        })
        .collect();

    let find = |id: Option<&str>| singles.iter().find(|d| Some(d.id.as_str()) == id);
    if let (Some(left), Some(right)) = (find(left_id), find(right_id))
        && left.id != right.id
    {
        let (l, r) = (&left.name, &right.name);
        let label = t!("{l} + {r} (stereo)", "{l} + {r} (stereo)", "{l} + {r} (立體聲)");
        let id = format!("stereo:{}+{}", left.id, right.id);
        result.push(group(id, label, [(left, ChannelMode::Left), (right, ChannelMode::Right)]));
    }
    result.extend(singles);
    result.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(id: &str, name: &str, pair: Option<&str>, leader: bool) -> AirPlayDevice {
        AirPlayDevice {
            id: id.into(),
            name: name.into(),
            model: "AudioAccessory5,1".into(),
            pair_id: pair.map(Into::into),
            pair_name: pair.map(|_| "Lounge".into()),
            pair_leader: leader,
            ..Default::default()
        }
    }

    #[test]
    fn stereo_groups() {
        let tv = AirPlayDevice { id: "TV".into(), model: "AppleTV14,1".into(), ..Default::default() };
        let devices = [
            pod("A", "Left", Some("P"), false),
            pod("B", "Right", Some("P"), true),
            pod("C", "Kitchen", None, false),
            pod("D", "Bath", None, false),
            tv,
        ];
        let plain = build(&devices, None, None);
        assert_eq!(plain.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["D", "C", "pair:P"]);
        let members: Vec<_> = plain[2].members.iter().map(|m| (m.device.id.as_str(), m.channel)).collect();
        assert_eq!(members, [("B", ChannelMode::Stereo), ("A", ChannelMode::Stereo)]);

        let own = build(&devices, Some("C"), Some("D"));
        let stereo = own.iter().find(|d| d.id == "stereo:C+D").unwrap();
        assert_eq!(own.len(), 4);
        assert_eq!((stereo.members[0].channel, stereo.members[1].channel), (ChannelMode::Left, ChannelMode::Right));
        // Members of a Home-app pair, and one HomePod on both sides, do not make a pair.
        assert_eq!(build(&devices, Some("A"), Some("C")).len(), 3);
        assert_eq!(build(&devices, Some("C"), Some("C")).len(), 3);
    }
}
