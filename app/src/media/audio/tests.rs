#[test]
fn smart_vad_adapts_to_floor_and_ignores_single_clicks() {
    let mut vad = SmartVad::new();
    for _ in 0..100 {
        assert!(!vad.update(-70.0, 0.05, SMART_DEFAULT_MARGIN_DB));
    }
    // One loud frame that RNNoise does not call speech is not enough.
    assert!(!vad.update(-20.0, 0.3, SMART_DEFAULT_MARGIN_DB));
    // Sustained speech opens it, and it holds through a short pause.
    assert!(vad.update(-30.0, 0.95, SMART_DEFAULT_MARGIN_DB));
    assert!(vad.update(-30.0, 0.9, SMART_DEFAULT_MARGIN_DB));
    for _ in 0..10 {
        assert!(vad.update(-70.0, 0.05, SMART_DEFAULT_MARGIN_DB));
    }
    for _ in 0..20 {
        vad.update(-70.0, 0.05, SMART_DEFAULT_MARGIN_DB);
    }
    assert!(!vad.update(-70.0, 0.05, SMART_DEFAULT_MARGIN_DB));
    // A noisy room raises the floor so steady noise stays closed.
    let mut noisy = SmartVad::new();
    for _ in 0..600 {
        noisy.update(-45.0, -1.0, SMART_DEFAULT_MARGIN_DB);
    }
    assert!(!noisy.update(-45.0, -1.0, SMART_DEFAULT_MARGIN_DB));
}

use super::*;

#[test]
fn muted_capture_is_never_transmitted_later_as_voice_preroll() {
    use std::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let outbox = crate::net::outbox::Outbox::start(stream);
    let shared = Arc::new(AudioShared::default());
    shared.processor.configure(false, false);
    shared.set_threshold_db(-100.0);
    shared.muted.store(true, Ordering::Relaxed);
    *shared.sender.lock() = Some(ClientSender::new(outbox.clone()));
    let mixer = Arc::new(Mixer::new());
    let mut capture = CaptureState {
        shared: shared.clone(),
        mixer,
        resampler: Resampler::new(24_000.0, 24_000.0),
        frame: vec![0.25; FRAME],
        quiet_frames: 0,
        was_speaking: false,
        lead_in: std::collections::VecDeque::from([vec![12_000; FRAME]]),
        ptt_release: 0,
        smart: SmartVad::new(),
        encoder: VoiceEncoder::new().unwrap(),
        started: Instant::now(),
        silence: SilenceWatch::default(),
        raw_signal: false,
        prioritized: true,
    };
    capture.finish_frame();
    assert!(
        capture.lead_in.is_empty(),
        "mute must erase pre-roll and never retain muted samples"
    );
    shared.muted.store(false, Ordering::Relaxed);
    capture.frame = vec![0.25; FRAME];
    capture.finish_frame();
    assert!(matches!(
        crate::protocol::read_packet::<_, ClientMsg>(&mut peer).unwrap(),
        ClientMsg::Speaking(true)
    ));
    assert!(matches!(
        crate::protocol::read_packet::<_, ClientMsg>(&mut peer).unwrap(),
        ClientMsg::AudioEncoded { seq: 0, .. }
    ));
    outbox.close();
    assert!(crate::protocol::read_packet::<_, ClientMsg>(&mut peer).is_err());
}

#[test]
fn capture_makes_20ms_frames_at_24khz_from_48khz() {
    let shared = Arc::new(AudioShared::default());
    let mixer = Arc::new(Mixer::new());
    shared.mic_test.store(true, Ordering::Relaxed);
    shared.processor.configure(false, false);
    shared.set_threshold_db(-100.0);
    let mut st = CaptureState {
        shared: shared.clone(),
        mixer: mixer.clone(),
        resampler: Resampler::new(48_000.0, RATE as f64),
        frame: Vec::with_capacity(FRAME),
        quiet_frames: VAD_TRAILING_FRAMES,
        was_speaking: false,
        lead_in: std::collections::VecDeque::new(),
        ptt_release: 0,
        smart: SmartVad::new(),
        encoder: VoiceEncoder::new().unwrap(),
        started: Instant::now(),
        silence: SilenceWatch::default(),
        raw_signal: false,
        prioritized: true,
    };
    // 100 ms of a 440 Hz tone at 48 kHz.
    let frame_buffer = st.frame.as_ptr();
    st.feed((0..4800).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5));
    assert_eq!(st.frame.as_ptr(), frame_buffer);
    let mut out = Vec::new();
    mixer.pull(&mut out, FRAME * 5);
    let heard = out.iter().filter(|v| v.abs() > 0.01).count();
    assert!(
        heard > FRAME * 4,
        "expected about 100 ms of audio at 24 kHz, got {heard} samples"
    );
    assert!(shared.level_db() > -10.0);
}

#[test]
fn received_voice_is_boosted_and_limited_with_saved_levels_and_mute() {
    let mixer = Mixer::new();
    let mut mixed = Vec::new();
    mixer.set_output_volume(0.5);
    mixer.set_user(1, 0.8, false);
    mixer.push(1, 0, &vec![8192; START_BUFFER]);
    mixer.pull(&mut mixed, START_BUFFER);
    let expected = 0.25 * 0.5 * 0.8 * 10.0f32.powf(3.0 / 20.0);
    assert!(mixed.iter().all(|sample| (sample - expected).abs() < 1e-6));

    mixer.set_user(1, 1.0, true);
    mixer.push(1, 1, &vec![8192; START_BUFFER]);
    mixer.push(SELF_TEST_ID, 0, &vec![8192; START_BUFFER]);
    mixer.pull(&mut mixed, START_BUFFER);
    assert!(mixed.iter().all(|&sample| sample == 0.125));

    mixer.set_output_volume(1.0);
    mixer.set_user(1, 1.0, false);
    mixer.push(1, 2, &vec![i16::MAX; START_BUFFER]);
    mixer.push(2, 0, &vec![i16::MAX; START_BUFFER]);
    mixer.pull(&mut mixed, START_BUFFER);
    assert!(mixed.iter().all(|&sample| (0.7..=1.0).contains(&sample)));
}

#[test]
fn stopping_one_screen_clears_only_its_audio_buffer() {
    let mixer = Mixer::new();
    let decoder = crate::media::video::Decoder::start(
        crate::media::video::PictureStore::default(),
        egui::Context::default(),
    );
    let packet = crate::media::voice::MusicEncoder::new()
        .unwrap()
        .encode(&[0.0; 1920])
        .unwrap();
    for owner in [1, 2] {
        decoder.watch_screen(owner);
        decoder.while_watching_screen(owner, || mixer.push_stream(owner, 0, 0, &packet));
    }
    assert!(mixer.streams.lock().contains_key(&1));
    decoder.unwatch_screen(1, &mixer);
    decoder.while_watching_screen(1, || mixer.push_stream(1, 1, 0, &packet));
    let streams = mixer.streams.lock();
    assert!(!streams.contains_key(&1));
    assert!(streams.contains_key(&2));
}

#[test]
fn silent_microphone_is_reported_only_after_a_long_run_of_zeros() {
    let mut watch = SilenceWatch::default();
    for _ in 0..SilenceWatch::NEVER_HEARD_FRAMES - 1 {
        assert!(!watch.frame(false));
    }
    assert!(
        watch.frame(false),
        "a device that never sent sound is reported after 8 s"
    );
    assert!(!watch.frame(true));
    // Once it has worked, pauses between words (zeros from virtual mics) are tolerated.
    for _ in 0..SilenceWatch::NEVER_HEARD_FRAMES * 2 {
        assert!(!watch.frame(false));
    }
    let mut reported = false;
    for _ in 0..SilenceWatch::WENT_SILENT_FRAMES {
        reported = watch.frame(false);
    }
    assert!(reported);
}
