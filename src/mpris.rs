// ============================================================================
// mpris.rs — Native Linux MPRIS2 D-Bus Media Controller via `gio::DBusConnection`
// ============================================================================

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

use gtk::gio;
use gtk::glib;
use gtk::glib::prelude::*;

const MPRIS_BUS_NAME: &str = "org.mpris.MediaPlayer2.AudioEngineV10";
const MPRIS_OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT_IFACE: &str = "org.mpris.MediaPlayer2";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";

const MPRIS_INTROSPECTION_XML: &str = r#"
<node>
  <interface name="org.mpris.MediaPlayer2">
    <method name="Raise"/>
    <method name="Quit"/>
    <property name="CanQuit" type="b" access="read"/>
    <property name="CanRaise" type="b" access="read"/>
    <property name="HasTrackList" type="b" access="read"/>
    <property name="Identity" type="s" access="read"/>
    <property name="DesktopEntry" type="s" access="read"/>
    <property name="SupportedUriSchemes" type="as" access="read"/>
    <property name="SupportedMimeTypes" type="as" access="read"/>
  </interface>
  <interface name="org.mpris.MediaPlayer2.Player">
    <method name="Next"/>
    <method name="Previous"/>
    <method name="Pause"/>
    <method name="PlayPause"/>
    <method name="Stop"/>
    <method name="Play"/>
    <method name="Seek">
      <arg name="Offset" type="x" direction="in"/>
    </method>
    <method name="SetPosition">
      <arg name="TrackId" type="o" direction="in"/>
      <arg name="Position" type="x" direction="in"/>
    </method>
    <property name="PlaybackStatus" type="s" access="read"/>
    <property name="LoopStatus" type="s" access="readwrite"/>
    <property name="Rate" type="d" access="read"/>
    <property name="Shuffle" type="b" access="readwrite"/>
    <property name="Metadata" type="a{sv}" access="read"/>
    <property name="Volume" type="d" access="readwrite"/>
    <property name="Position" type="x" access="read"/>
    <property name="MinimumRate" type="d" access="read"/>
    <property name="MaximumRate" type="d" access="read"/>
    <property name="CanGoNext" type="b" access="read"/>
    <property name="CanGoPrevious" type="b" access="read"/>
    <property name="CanPlay" type="b" access="read"/>
    <property name="CanPause" type="b" access="read"/>
    <property name="CanSeek" type="b" access="read"/>
    <property name="CanControl" type="b" access="read"/>
  </interface>
</node>
"#;

#[derive(Clone, Debug)]
pub enum MprisCommand {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    SeekOffsetUs(i64),
    SetPositionUs(i64),
    SetVolume(f64),
    SetShuffle(bool),
    SetLoopStatus(String),
    Raise,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MprisSnapshot {
    pub playback_status: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_us: i64,
    pub position_us: i64,
    pub volume: f64,
    pub shuffle: bool,
    pub loop_status: String,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_play: bool,
    pub track_index: usize,
}

impl Default for MprisSnapshot {
    fn default() -> Self {
        Self {
            playback_status: "Stopped".to_string(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_us: 0,
            position_us: 0,
            volume: 0.8,
            shuffle: false,
            loop_status: "None".to_string(),
            can_go_next: false,
            can_go_previous: false,
            can_play: false,
            track_index: 0,
        }
    }
}

fn build_metadata_variant(snap: &MprisSnapshot) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    let track_obj = glib::variant::ObjectPath::try_from(format!(
        "/org/mpris/MediaPlayer2/track/{}",
        snap.track_index
    ))
    .unwrap_or_else(|_| {
        glib::variant::ObjectPath::try_from("/org/mpris/MediaPlayer2/track/0").unwrap()
    });
    dict.insert("mpris:trackid", track_obj);
    if snap.duration_us > 0 {
        dict.insert("mpris:length", snap.duration_us);
    }
    if !snap.title.is_empty() {
        dict.insert("xesam:title", snap.title.as_str());
    }
    if !snap.artist.is_empty() {
        dict.insert("xesam:artist", vec![snap.artist.as_str()]);
    }
    if !snap.album.is_empty() {
        dict.insert("xesam:album", snap.album.as_str());
    }
    dict.end()
}

pub struct MprisController {
    snapshot: Rc<RefCell<MprisSnapshot>>,
    conn: Rc<RefCell<Option<gio::DBusConnection>>>,
    _owner_id: gio::OwnerId,
}

impl MprisController {
    pub fn start(cmd_tx: mpsc::Sender<MprisCommand>) -> Self {
        let snapshot = Rc::new(RefCell::new(MprisSnapshot::default()));
        let conn_slot: Rc<RefCell<Option<gio::DBusConnection>>> = Rc::new(RefCell::new(None));
        let reg_ids: Rc<RefCell<Vec<gio::RegistrationId>>> = Rc::new(RefCell::new(Vec::new()));

        let snap_acq = Rc::clone(&snapshot);
        let conn_acq = Rc::clone(&conn_slot);
        let regs_acq = Rc::clone(&reg_ids);

        let owner_id = gio::bus_own_name(
            gio::BusType::Session,
            MPRIS_BUS_NAME,
            gio::BusNameOwnerFlags::NONE,
            move |connection, _| {
                let Ok(node) = gio::DBusNodeInfo::for_xml(MPRIS_INTROSPECTION_XML) else {
                    return;
                };
                *conn_acq.borrow_mut() = Some(connection.clone());

                if let Some(root_iface) = node.lookup_interface(ROOT_IFACE) {
                    let tx_m = cmd_tx.clone();
                    if let Ok(id) = connection
                        .register_object(MPRIS_OBJECT_PATH, &root_iface)
                        .method_call(move |_, _, _, _, method, _, inv| {
                            match method {
                                "Raise" => {
                                    let _ = tx_m.send(MprisCommand::Raise);
                                }
                                "Quit" => {
                                    let _ = tx_m.send(MprisCommand::Quit);
                                }
                                _ => {}
                            }
                            inv.return_value(None);
                        })
                        .property(|_, _, _, _, prop| match prop {
                            "CanQuit" | "CanRaise" => true.to_variant(),
                            "HasTrackList" => false.to_variant(),
                            "Identity" => "Audio Engine V11".to_variant(),
                            "DesktopEntry" => "io.github.leumicard_code.AudioEngineV10".to_variant(),
                            "SupportedUriSchemes" => vec!["file"].to_variant(),
                            "SupportedMimeTypes" => vec![
                                "audio/mpeg",
                                "audio/flac",
                                "audio/x-flac",
                                "audio/wav",
                                "audio/x-wav",
                                "audio/ogg",
                                "audio/mp4",
                                "audio/aac",
                                "audio/opus",
                                "audio/aiff",
                            ]
                            .to_variant(),
                            _ => "".to_variant(),
                        })
                        .build()
                    {
                        regs_acq.borrow_mut().push(id);
                    }
                }

                if let Some(player_iface) = node.lookup_interface(PLAYER_IFACE) {
                    let tx_m = cmd_tx.clone();
                    let snap_p = Rc::clone(&snap_acq);
                    let tx_set = cmd_tx.clone();

                    if let Ok(id) = connection
                        .register_object(MPRIS_OBJECT_PATH, &player_iface)
                        .method_call(move |_, _, _, _, method, params, inv| {
                            match method {
                                "Play" => {
                                    let _ = tx_m.send(MprisCommand::Play);
                                }
                                "Pause" => {
                                    let _ = tx_m.send(MprisCommand::Pause);
                                }
                                "PlayPause" => {
                                    let _ = tx_m.send(MprisCommand::PlayPause);
                                }
                                "Stop" => {
                                    let _ = tx_m.send(MprisCommand::Stop);
                                }
                                "Next" => {
                                    let _ = tx_m.send(MprisCommand::Next);
                                }
                                "Previous" => {
                                    let _ = tx_m.send(MprisCommand::Previous);
                                }
                                "Seek" => {
                                    if let Some(offset) = params.child_value(0).get::<i64>() {
                                        let _ = tx_m.send(MprisCommand::SeekOffsetUs(offset));
                                    }
                                }
                                "SetPosition" => {
                                    if let Some(pos) = params.child_value(1).get::<i64>() {
                                        let _ = tx_m.send(MprisCommand::SetPositionUs(pos));
                                    }
                                }
                                _ => {}
                            }
                            inv.return_value(None);
                        })
                        .property(move |_, _, _, _, prop| {
                            let s = snap_p.borrow();
                            match prop {
                                "PlaybackStatus" => s.playback_status.to_variant(),
                                "LoopStatus" => s.loop_status.to_variant(),
                                "Rate" | "MinimumRate" | "MaximumRate" => 1.0_f64.to_variant(),
                                "Shuffle" => s.shuffle.to_variant(),
                                "Metadata" => build_metadata_variant(&s),
                                "Volume" => s.volume.to_variant(),
                                "Position" => s.position_us.to_variant(),
                                "CanGoNext" => s.can_go_next.to_variant(),
                                "CanGoPrevious" => s.can_go_previous.to_variant(),
                                "CanPlay" => s.can_play.to_variant(),
                                "CanPause" | "CanSeek" | "CanControl" => true.to_variant(),
                                _ => "".to_variant(),
                            }
                        })
                        .set_property(move |_, _, _, _, prop, val| match prop {
                            "Volume" => {
                                if let Some(v) = val.get::<f64>() {
                                    let _ = tx_set.send(MprisCommand::SetVolume(v));
                                    return true;
                                }
                                false
                            }
                            "Shuffle" => {
                                if let Some(b) = val.get::<bool>() {
                                    let _ = tx_set.send(MprisCommand::SetShuffle(b));
                                    return true;
                                }
                                false
                            }
                            "LoopStatus" => {
                                if let Some(l) = val.get::<String>() {
                                    let _ = tx_set.send(MprisCommand::SetLoopStatus(l));
                                    return true;
                                }
                                false
                            }
                            _ => false,
                        })
                        .build()
                    {
                        regs_acq.borrow_mut().push(id);
                    }
                }
            },
            |_, _| {},
            |_, _| {},
        );

        Self {
            snapshot,
            conn: conn_slot,
            _owner_id: owner_id,
        }
    }

    pub fn update(&self, new_snap: MprisSnapshot) {
        let mut changed: Vec<(&str, glib::Variant)> = Vec::new();
        {
            let mut prev = self.snapshot.borrow_mut();
            if prev.playback_status != new_snap.playback_status {
                changed.push(("PlaybackStatus", new_snap.playback_status.to_variant()));
            }
            if prev.loop_status != new_snap.loop_status {
                changed.push(("LoopStatus", new_snap.loop_status.to_variant()));
            }
            if prev.shuffle != new_snap.shuffle {
                changed.push(("Shuffle", new_snap.shuffle.to_variant()));
            }
            if (prev.volume - new_snap.volume).abs() > 0.005 {
                changed.push(("Volume", new_snap.volume.to_variant()));
            }
            if prev.can_go_next != new_snap.can_go_next {
                changed.push(("CanGoNext", new_snap.can_go_next.to_variant()));
            }
            if prev.can_go_previous != new_snap.can_go_previous {
                changed.push(("CanGoPrevious", new_snap.can_go_previous.to_variant()));
            }
            if prev.can_play != new_snap.can_play {
                changed.push(("CanPlay", new_snap.can_play.to_variant()));
            }
            if prev.title != new_snap.title
                || prev.artist != new_snap.artist
                || prev.album != new_snap.album
                || prev.duration_us != new_snap.duration_us
                || prev.track_index != new_snap.track_index
            {
                changed.push(("Metadata", build_metadata_variant(&new_snap)));
            }
            *prev = new_snap;
        }

        if changed.is_empty() {
            return;
        }
        if let Some(ref conn) = *self.conn.borrow() {
            let dict = glib::VariantDict::new(None);
            for (k, v) in changed {
                dict.insert_value(k, &v);
            }
            let changed_dict = dict.end();
            let invalidated: Vec<&str> = Vec::new();
            let params = glib::Variant::tuple_from_iter([
                PLAYER_IFACE.to_variant(),
                changed_dict,
                invalidated.to_variant(),
            ]);
            let _ = conn.emit_signal(
                None,
                MPRIS_OBJECT_PATH,
                PROPERTIES_IFACE,
                "PropertiesChanged",
                Some(&params),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_variant_has_asv_signature() {
        let snap = MprisSnapshot {
            title: "Audiophile Test".to_string(),
            artist: "Shay Kadosh".to_string(),
            album: "Master".to_string(),
            duration_us: 120_000_000,
            track_index: 2,
            ..Default::default()
        };
        let meta = build_metadata_variant(&snap);
        assert_eq!(meta.type_().as_str(), "a{sv}");
    }
}
