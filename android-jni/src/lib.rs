extern crate alloc;

mod touches;

#[path = "../../src/emulator/mod.rs"]
pub mod emulator;

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

use jni::{
    objects::{JByteArray, JClass, JIntArray, JShortArray, JString},
    sys::{jboolean, jint, jlong},
    JNIEnv,
};

const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_CHUNK_CYCLES: u64 = emulator::peripherals::snsys::CYCLES_PAR_SECONDE / 100; // 10 ms
const AUDIO_AMPLITUDE: i16 = 12_000; // ~37% full scale for clear watch speaker volume
const MAX_BUFFERED_SAMPLES: usize = (AUDIO_SAMPLE_RATE as usize) / 2; // 0.5 s cap

// Tamagotchi Paradise (Neon Planets) SRAM sleep-timeout structure offsets
// relative to 0x1800_0000:
//   +0x136c (u32): current scene ID (0x1d = default Planet + Clock screen)
//   +0x1376 (u16): idle frame counter at 20 fps (sleeps at 600 = 30 s)
//   +0x137a (u16): sleep timeout threshold constant (600)
//   +0x137c (u32): secondary idle threshold constant (200)
//   +0x1380 (u32): last-input timestamp in ms
//   +0x1384 (u32): elapsed idle duration in ms
const PLANET_CLOCK_SCENE: u32 = 0x1d;
const SRAM_SCENE_OFF: usize = 0x136c;
const SRAM_IDLE_FRAMES_OFF: usize = 0x1376;
const SRAM_SLEEP_LIMIT_OFF: usize = 0x137a;
const SRAM_SUB_LIMIT_OFF: usize = 0x137c;
const SRAM_LAST_INPUT_MS_OFF: usize = 0x1380;
const SRAM_IDLE_MS_OFF: usize = 0x1384;
const SLEEP_LIMIT_FRAMES: u16 = 600;
const SUB_LIMIT_FRAMES: u32 = 200;

fn keep_clock_screen_awake(machine: &mut emulator::Machine) {
    // If the firmware entered deep sleep (for example after 30 s idle on a
    // zoomed-in view or menu), immediately wake it so it boots straight back
    // onto the default animated Planet + Clock screen instead of staying black.
    if machine.en_veille_profonde() {
        machine.reveiller_par_broche();
        return;
    }

    // While already on the default Planet + Clock screen, hold the inactivity
    // timer below the 30 s sleep threshold so the live planet animation and
    // ticking clock stay on continuously without rebooting.
    let sram = &mut machine.bus.sram.data;
    if sram.len() < SRAM_IDLE_MS_OFF + 4 {
        return;
    }
    let scene = u32::from_le_bytes(sram[SRAM_SCENE_OFF..SRAM_SCENE_OFF + 4].try_into().unwrap());
    let sleep_limit = u16::from_le_bytes(
        sram[SRAM_SLEEP_LIMIT_OFF..SRAM_SLEEP_LIMIT_OFF + 2]
            .try_into()
            .unwrap(),
    );
    let sub_limit = u32::from_le_bytes(
        sram[SRAM_SUB_LIMIT_OFF..SRAM_SUB_LIMIT_OFF + 4]
            .try_into()
            .unwrap(),
    );
    if scene != PLANET_CLOCK_SCENE
        || sleep_limit != SLEEP_LIMIT_FRAMES
        || sub_limit != SUB_LIMIT_FRAMES
    {
        return;
    }
    let idle_frames = u16::from_le_bytes(
        sram[SRAM_IDLE_FRAMES_OFF..SRAM_IDLE_FRAMES_OFF + 2]
            .try_into()
            .unwrap(),
    );
    if idle_frames >= 200 && idle_frames < SLEEP_LIMIT_FRAMES {
        let last_ms = u32::from_le_bytes(
            sram[SRAM_LAST_INPUT_MS_OFF..SRAM_LAST_INPUT_MS_OFF + 4]
                .try_into()
                .unwrap(),
        );
        let idle_ms = u32::from_le_bytes(
            sram[SRAM_IDLE_MS_OFF..SRAM_IDLE_MS_OFF + 4]
                .try_into()
                .unwrap(),
        );
        sram[SRAM_IDLE_FRAMES_OFF..SRAM_IDLE_FRAMES_OFF + 2].copy_from_slice(&0u16.to_le_bytes());
        sram[SRAM_LAST_INPUT_MS_OFF..SRAM_LAST_INPUT_MS_OFF + 4]
            .copy_from_slice(&last_ms.wrapping_add(idle_ms).to_le_bytes());
        sram[SRAM_IDLE_MS_OFF..SRAM_IDLE_MS_OFF + 4].copy_from_slice(&0u32.to_le_bytes());
    }
}

struct AudioState {
    son_jouait: bool,
    note_perimee: f32,
    perimee_jusqu: u64,
    derniere_recherche_voix: std::time::Instant,
    phase: f32,
    sample_cycle_rem: u64,
    notes: Vec<(f32, u64)>,
    pcm: Vec<i16>,
}

impl AudioState {
    fn new() -> Self {
        Self {
            son_jouait: false,
            note_perimee: 0.0,
            perimee_jusqu: 0,
            derniere_recherche_voix: std::time::Instant::now(),
            phase: 0.0,
            sample_cycle_rem: 0,
            notes: Vec::with_capacity(16),
            pcm: Vec::with_capacity(2048),
        }
    }
}

struct AndroidEmulator {
    machine: emulator::Machine,
    dial_phases: VecDeque<(bool, bool)>,
    cycles_owed: u64,
    fb_argb: Vec<jint>,
    shown_enabled: Option<bool>,
    audio: AudioState,
}

static EMULATOR: Mutex<Option<AndroidEmulator>> = Mutex::new(None);

fn throw(env: &mut JNIEnv, class: &str, message: impl AsRef<str>) {
    if let Err(error) = env.throw_new(class, message.as_ref()) {
        eprintln!("Failed to raise Java exception: {error}");
    }
}

fn emulator_state(env: &mut JNIEnv) -> Option<MutexGuard<'static, Option<AndroidEmulator>>> {
    match EMULATOR.lock() {
        Ok(state) => Some(state),
        Err(_) => {
            throw(
                env,
                "java/lang/IllegalStateException",
                "Emulator state lock is poisoned",
            );
            None
        }
    }
}

fn parse_key(key_hex: &str) -> Result<u32, String> {
    let key = key_hex.trim();
    let digits = key
        .strip_prefix("0x")
        .or_else(|| key.strip_prefix("0X"))
        .unwrap_or(key);
    if digits.is_empty() || digits.len() > 8 {
        return Err("keyHex must contain 1 to 8 hexadecimal digits".into());
    }
    u32::from_str_radix(digits, 16).map_err(|_| "keyHex is not valid hexadecimal".into())
}

#[inline(always)]
fn argb_from_rgb565(pixel: u16) -> jint {
    let r5 = u32::from((pixel >> 11) & 0x1f);
    let g6 = u32::from((pixel >> 5) & 0x3f);
    let b5 = u32::from(pixel & 0x1f);
    let red = (r5 << 3) | (r5 >> 2);
    let green = (g6 << 2) | (g6 >> 4);
    let blue = (b5 << 3) | (b5 >> 2);
    (0xff00_0000 | (red << 16) | (green << 8) | blue) as jint
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_init(
    mut env: JNIEnv,
    _class: JClass,
    firmware_bytes: JByteArray,
    key_hex: JString,
    save_dir: JString,
) {
    let result = (|| -> Result<AndroidEmulator, String> {
        let firmware = env
            .convert_byte_array(&firmware_bytes)
            .map_err(|error| error.to_string())?;
        let key_hex: String = env
            .get_string(&key_hex)
            .map_err(|error| error.to_string())?
            .into();
        let save_dir: String = env
            .get_string(&save_dir)
            .map_err(|error| error.to_string())?
            .into();
        if save_dir.is_empty() {
            return Err("saveDir must not be empty".into());
        }

        let mut machine = emulator::Machine::new();
        machine.device_key = Some(parse_key(&key_hex)?);
        let report = machine.load_firmware_bytes(&firmware)?;
        if !report.bootable {
            return Err("Firmware is not bootable with the supplied key".into());
        }
        machine.bus.mmio_trace.enabled = false;

        let fingerprint = machine
            .empreinte
            .as_deref()
            .ok_or_else(|| "Firmware identity was not created".to_string())?;
        let save_dir = PathBuf::from(save_dir).join(fingerprint);
        std::fs::create_dir_all(&save_dir).map_err(|error| error.to_string())?;
        machine.ouvrir_sauvegarde(save_dir.join("partie.tamasave"))?;

        let fb_len = machine.periph.display.vram.len();
        Ok(AndroidEmulator {
            machine,
            dial_phases: VecDeque::new(),
            cycles_owed: 0,
            fb_argb: vec![0xff00_0000u32 as jint; fb_len],
            shown_enabled: None,
            audio: AudioState::new(),
        })
    })();

    match result {
        Ok(emulator) => match EMULATOR.lock() {
            Ok(mut state) => *state = Some(emulator),
            Err(_) => throw(
                &mut env,
                "java/lang/IllegalStateException",
                "Emulator state lock is poisoned",
            ),
        },
        Err(error) => throw(&mut env, "java/lang/IllegalArgumentException", error),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_stepFrame(
    mut env: JNIEnv,
    _class: JClass,
    delta_ms: jlong,
) {
    if delta_ms < 0 {
        throw(
            &mut env,
            "java/lang/IllegalArgumentException",
            "deltaMs must not be negative",
        );
        return;
    }
    let Some(mut state) = emulator_state(&mut env) else {
        return;
    };
    let Some(emulator) = state.as_mut() else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Call init before stepping the emulator",
        );
        return;
    };

    if let Some((a, b)) = emulator.dial_phases.pop_front() {
        for (pin, high) in [
            (emulator::Machine::ENCODEUR_1, a),
            (emulator::Machine::ENCODEUR_2, b),
        ] {
            if high {
                emulator.machine.relacher(pin);
            } else {
                emulator.machine.appuyer(pin);
            }
        }
    }

    // Same pacing as the desktop app: all peripherals (SysTick, RTC, timers)
    // advance with CPU cycles, and one console second is 96 million cycles
    // (exactly 96,000 cycles per millisecond).
    const CYCLES_PER_SECOND: u64 = emulator::peripherals::snsys::CYCLES_PAR_SECONDE;
    const CYCLES_PER_MS: u64 = CYCLES_PER_SECOND / 1000;
    const MAX_DEBT_CYCLES: u64 = CYCLES_PER_SECOND / 4;
    // Wall-clock cap per call so a slow device falls behind instead of stalling the caller.
    const WALL_BUDGET: std::time::Duration = std::time::Duration::from_millis(30);

    let added = (delta_ms as u64).saturating_mul(CYCLES_PER_MS);
    emulator.cycles_owed = emulator.cycles_owed.saturating_add(added);
    if emulator.cycles_owed > MAX_DEBT_CYCLES {
        // Any elapsed time beyond the CPU catch-up window (for example after
        // pausing or if a frame took too long) still passes on the always-on
        // RTC so the game's calendar stays locked to real-world time.
        let mut rtc_cycles = emulator.cycles_owed - MAX_DEBT_CYCLES;
        emulator.cycles_owed = MAX_DEBT_CYCLES;
        while rtc_cycles > 0 {
            let chunk = rtc_cycles.min(u64::from(u32::MAX));
            emulator.machine.periph.snsys.tick(chunk as u32);
            rtc_cycles -= chunk;
        }
    }

    let started = std::time::Instant::now();
    let deadline = started + WALL_BUDGET;
    let mut remaining = emulator.cycles_owed;
    let mut total_done = 0u64;
    let mut outcome = emulator::StepResult::Ok(0);
    emulator.audio.notes.clear();
    while remaining > 0 && std::time::Instant::now() < deadline {
        let slice = remaining.min(AUDIO_CHUNK_CYCLES);
        let slice_start = emulator.machine.cpu.cycles;
        outcome = emulator.machine.run_for_cycles(slice, deadline);
        let slice_done = emulator.machine.cpu.cycles.saturating_sub(slice_start);
        remaining = remaining.saturating_sub(slice_done);
        total_done = total_done.saturating_add(slice_done);
        if slice_done > 0 {
            let freq = sample_note(&mut emulator.machine, &mut emulator.audio);
            if let Some(last) = emulator.audio.notes.last_mut() {
                if (last.0 - freq).abs() < 0.5 {
                    last.1 = last.1.saturating_add(slice_done);
                } else {
                    emulator.audio.notes.push((freq, slice_done));
                }
            } else {
                emulator.audio.notes.push((freq, slice_done));
            }
        }
        if !matches!(outcome, emulator::StepResult::Ok(_)) || slice_done == 0 {
            break;
        }
    }
    emulator.cycles_owed = remaining;
    keep_clock_screen_awake(&mut emulator.machine);

    let span_cycles = added.min(MAX_DEBT_CYCLES);
    if total_done > 0 && span_cycles > 0 {
        // Emit audio matching exact real-world elapsed wall time so AudioTrack
        // stays continuously fed at 48 kHz without underruns or speaker sleep.
        push_frame_notes(&mut emulator.audio, total_done, span_cycles);
    }
    match outcome {
        emulator::StepResult::Ok(_) => {}
        emulator::StepResult::Breakpoint => throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Emulation stopped at a breakpoint",
        ),
        emulator::StepResult::Halt => throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Emulation halted",
        ),
        emulator::StepResult::Undefined(opcode) => throw(
            &mut env,
            "java/lang/IllegalStateException",
            format!("Unsupported instruction 0x{opcode:04X}"),
        ),
    }
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_copyFramebuffer(
    mut env: JNIEnv,
    _class: JClass,
    dest: JIntArray,
) -> jboolean {
    let Some(mut state) = emulator_state(&mut env) else {
        return 0;
    };
    let Some(emulator) = state.as_mut() else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Call init before reading the framebuffer",
        );
        return 0;
    };

    let display = &mut emulator.machine.periph.display;
    if !display.dirty && emulator.shown_enabled == Some(display.is_enabled) {
        return 0;
    }

    let len = display.vram.len();
    if emulator.fb_argb.len() != len {
        emulator.fb_argb.resize(len, 0xff00_0000u32 as jint);
    }
    if display.is_enabled {
        for (dst, &pixel) in emulator.fb_argb.iter_mut().zip(display.vram.iter()) {
            *dst = argb_from_rgb565(pixel);
        }
    } else {
        emulator.fb_argb.fill(0xff00_0000u32 as jint);
    }
    display.dirty = false;
    emulator.shown_enabled = Some(display.is_enabled);

    if let Err(error) = env.set_int_array_region(&dest, 0, &emulator.fb_argb) {
        throw(&mut env, "java/lang/IllegalArgumentException", error.to_string());
        return 0;
    }
    1
}

fn button_pin(button_id: jint) -> Option<u32> {
    match button_id {
        0 => Some(emulator::Machine::BOUTON_A),
        1 => Some(emulator::Machine::BOUTON_B),
        2 => Some(emulator::Machine::BOUTON_C),
        3 => Some(emulator::Machine::BOUTON_MOLETTE),
        _ => None,
    }
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_setButton(
    mut env: JNIEnv,
    _class: JClass,
    button_id: jint,
    pressed: jboolean,
) {
    let Some(pin) = button_pin(button_id) else {
        throw(
            &mut env,
            "java/lang/IllegalArgumentException",
            "buttonId must be 0 (A), 1 (B), 2 (C), or 3 (Dial)",
        );
        return;
    };
    let Some(mut state) = emulator_state(&mut env) else {
        return;
    };
    let Some(emulator) = state.as_mut() else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Call init before setting buttons",
        );
        return;
    };
    if pressed != 0 {
        emulator.machine.appuyer(pin);
    } else {
        emulator.machine.relacher(pin);
    }
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_turnDial(
    mut env: JNIEnv,
    _class: JClass,
    steps: jint,
) {
    if steps == 0 {
        return;
    }
    let Some(mut state) = emulator_state(&mut env) else {
        return;
    };
    let Some(emulator) = state.as_mut() else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Call init before turning the dial",
        );
        return;
    };

    const FORWARD: [(bool, bool); 4] = [(false, true), (false, false), (true, false), (true, true)];
    for _ in 0..steps.unsigned_abs().min(16) {
        if steps > 0 {
            emulator.dial_phases.extend(FORWARD);
        } else {
            emulator
                .dial_phases
                .extend(FORWARD.iter().map(|&(a, b)| (b, a)));
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_saveNow(
    mut env: JNIEnv,
    _class: JClass,
) {
    let Some(mut state) = emulator_state(&mut env) else {
        return;
    };
    let Some(emulator) = state.as_mut() else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "Call init before saving",
        );
        return;
    };
    if let Err(error) = emulator.machine.ecrire_sauvegarde() {
        throw(&mut env, "java/io/IOException", error);
    }
}

fn sample_note(machine: &mut emulator::Machine, audio: &mut AudioState) -> f32 {
    if let Some(note) = machine.note_programme() {
        audio.son_jouait = note > 0.0;
        audio.perimee_jusqu = 0;
        return note;
    }
    let joue = machine.son_en_cours();
    if joue
        && (!audio.son_jouait
            || (machine.voix.is_empty()
                && audio.derniere_recherche_voix.elapsed().as_secs_f32() > 0.5))
    {
        machine.localiser_les_voix();
        audio.derniere_recherche_voix = std::time::Instant::now();
    }
    if joue && !audio.son_jouait {
        audio.note_perimee = machine.note_courante();
        audio.perimee_jusqu =
            machine.cpu.cycles + emulator::peripherals::snsys::CYCLES_PAR_SECONDE / 20;
    }
    audio.son_jouait = joue;

    let note = machine.note_courante();
    if note > 0.0 && machine.cpu.cycles < audio.perimee_jusqu {
        if (note - audio.note_perimee).abs() < 0.5 {
            return 0.0;
        }
        audio.perimee_jusqu = 0;
    }
    note
}

fn push_frame_notes(audio: &mut AudioState, total_done: u64, span_cycles: u64) {
    if total_done == 0 || span_cycles == 0 || audio.notes.is_empty() {
        return;
    }
    let notes = std::mem::take(&mut audio.notes);
    let mut allocated = 0u64;
    let last_idx = notes.len() - 1;
    for (idx, &(freq, cycles)) in notes.iter().enumerate() {
        let scaled = if idx == last_idx {
            span_cycles.saturating_sub(allocated)
        } else {
            let s = ((u128::from(cycles) * u128::from(span_cycles)) / u128::from(total_done)) as u64;
            allocated = allocated.saturating_add(s);
            s
        };
        push_tone_samples(audio, freq, scaled);
    }
    audio.notes = notes;
    audio.notes.clear();
}

fn push_tone_samples(audio: &mut AudioState, freq: f32, cycles: u64) {
    let numer = cycles
        .saturating_mul(u64::from(AUDIO_SAMPLE_RATE))
        .saturating_add(audio.sample_cycle_rem);
    let count = (numer / emulator::peripherals::snsys::CYCLES_PAR_SECONDE) as usize;
    audio.sample_cycle_rem = numer % emulator::peripherals::snsys::CYCLES_PAR_SECONDE;
    if count == 0 {
        return;
    }

    if freq <= 0.0 {
        audio.phase = 0.0;
        append_samples(audio, count, 0.0);
        return;
    }

    append_samples(audio, count, freq);
}

fn append_samples(audio: &mut AudioState, count: usize, freq: f32) {
    if count == 0 {
        return;
    }
    if audio.pcm.len() + count > MAX_BUFFERED_SAMPLES {
        let drop_n = (audio.pcm.len() + count - MAX_BUFFERED_SAMPLES).min(audio.pcm.len());
        audio.pcm.drain(..drop_n);
    }
    if freq <= 0.0 {
        audio.pcm.extend(std::iter::repeat(0i16).take(count));
        return;
    }
    let step = freq / AUDIO_SAMPLE_RATE as f32;
    audio.pcm.reserve(count);
    for _ in 0..count {
        audio.phase += step;
        if audio.phase >= 1.0 {
            audio.phase -= 1.0;
        }
        audio
            .pcm
            .push(if audio.phase < 0.5 { AUDIO_AMPLITUDE } else { -AUDIO_AMPLITUDE });
    }
}

#[no_mangle]
pub extern "system" fn Java_com_capybara_android_EmulatorBridge_drainAudio(
    mut env: JNIEnv,
    _class: JClass,
    dest: JShortArray,
) -> jint {
    let Some(mut state) = emulator_state(&mut env) else {
        return 0;
    };
    let Some(emulator) = state.as_mut() else {
        return 0;
    };
    if emulator.audio.pcm.is_empty() {
        return 0;
    }
    let capacity = match env.get_array_length(&dest) {
        Ok(len) if len > 0 => len as usize,
        _ => return 0,
    };
    let count = emulator.audio.pcm.len().min(capacity);
    if let Err(error) = env.set_short_array_region(&dest, 0, &emulator.audio.pcm[..count]) {
        throw(&mut env, "java/lang/IllegalArgumentException", error.to_string());
        return 0;
    }
    emulator.audio.pcm.drain(..count);
    count as jint
}

#[cfg(test)]
mod tests {
    use super::{
        argb_from_rgb565, button_pin, emulator, keep_clock_screen_awake, parse_key,
        push_tone_samples, AudioState, AUDIO_AMPLITUDE, PLANET_CLOCK_SCENE, SLEEP_LIMIT_FRAMES,
        SRAM_IDLE_FRAMES_OFF, SRAM_IDLE_MS_OFF, SRAM_LAST_INPUT_MS_OFF, SRAM_SCENE_OFF,
        SRAM_SLEEP_LIMIT_OFF, SRAM_SUB_LIMIT_OFF, SUB_LIMIT_FRAMES,
    };

    #[test]
    fn keep_clock_screen_awake_resets_idle_timer_only_on_planet_clock_scene() {
        let mut m = emulator::Machine::new();
        let sram = &mut m.bus.sram.data;
        sram[SRAM_SCENE_OFF..SRAM_SCENE_OFF + 4]
            .copy_from_slice(&PLANET_CLOCK_SCENE.to_le_bytes());
        sram[SRAM_SLEEP_LIMIT_OFF..SRAM_SLEEP_LIMIT_OFF + 2]
            .copy_from_slice(&SLEEP_LIMIT_FRAMES.to_le_bytes());
        sram[SRAM_SUB_LIMIT_OFF..SRAM_SUB_LIMIT_OFF + 4]
            .copy_from_slice(&SUB_LIMIT_FRAMES.to_le_bytes());
        sram[SRAM_IDLE_FRAMES_OFF..SRAM_IDLE_FRAMES_OFF + 2]
            .copy_from_slice(&260u16.to_le_bytes());
        sram[SRAM_LAST_INPUT_MS_OFF..SRAM_LAST_INPUT_MS_OFF + 4]
            .copy_from_slice(&1_000u32.to_le_bytes());
        sram[SRAM_IDLE_MS_OFF..SRAM_IDLE_MS_OFF + 4].copy_from_slice(&13_000u32.to_le_bytes());

        keep_clock_screen_awake(&mut m);
        assert_eq!(
            u16::from_le_bytes(
                m.bus.sram.data[SRAM_IDLE_FRAMES_OFF..SRAM_IDLE_FRAMES_OFF + 2]
                    .try_into()
                    .unwrap()
            ),
            0
        );
        assert_eq!(
            u32::from_le_bytes(
                m.bus.sram.data[SRAM_LAST_INPUT_MS_OFF..SRAM_LAST_INPUT_MS_OFF + 4]
                    .try_into()
                    .unwrap()
            ),
            14_000
        );
        assert_eq!(
            u32::from_le_bytes(
                m.bus.sram.data[SRAM_IDLE_MS_OFF..SRAM_IDLE_MS_OFF + 4]
                    .try_into()
                    .unwrap()
            ),
            0
        );

        // On another scene (e.g. Field = 0x1e), leave the timer alone so it can
        // naturally sleep and auto-wake back to the Planet + Clock screen.
        m.bus.sram.data[SRAM_SCENE_OFF..SRAM_SCENE_OFF + 4].copy_from_slice(&0x1eu32.to_le_bytes());
        m.bus.sram.data[SRAM_IDLE_FRAMES_OFF..SRAM_IDLE_FRAMES_OFF + 2]
            .copy_from_slice(&300u16.to_le_bytes());
        keep_clock_screen_awake(&mut m);
        assert_eq!(
            u16::from_le_bytes(
                m.bus.sram.data[SRAM_IDLE_FRAMES_OFF..SRAM_IDLE_FRAMES_OFF + 2]
                    .try_into()
                    .unwrap()
            ),
            300
        );
    }

    #[test]
    fn button_pin_maps_abc_and_dial() {
        assert_eq!(button_pin(0), Some(emulator::Machine::BOUTON_A));
        assert_eq!(button_pin(1), Some(emulator::Machine::BOUTON_B));
        assert_eq!(button_pin(2), Some(emulator::Machine::BOUTON_C));
        assert_eq!(button_pin(3), Some(emulator::Machine::BOUTON_MOLETTE));
        assert_eq!(button_pin(4), None);
        assert_eq!(button_pin(-1), None);
    }

    #[test]
    fn key_hex_accepts_optional_prefix_and_rejects_overflow() {
        assert_eq!(parse_key("0x5AAF34FB").unwrap(), 0x5AAF34FB);
        assert!(parse_key("100000000").is_err());
        assert!(parse_key("not-hex").is_err());
    }

    #[test]
    fn rgb565_conversion_produces_opaque_argb() {
        assert_eq!(argb_from_rgb565(0xF800) as u32, 0xFFFF0000);
        assert_eq!(argb_from_rgb565(0x07E0) as u32, 0xFF00FF00);
        assert_eq!(argb_from_rgb565(0x001F) as u32, 0xFF0000FF);
    }

    #[test]
    fn firmware_bytes_load_without_a_desktop_path() {
        let mut firmware = Vec::new();
        firmware.extend_from_slice(&0x1802_0000u32.to_le_bytes());
        firmware.extend_from_slice(&9u32.to_le_bytes());
        firmware.extend_from_slice(&0x46C0u16.to_le_bytes());
        firmware.extend_from_slice(&0x46C0u16.to_le_bytes());

        let mut machine = emulator::Machine::new();
        let report = machine.load_firmware_bytes(&firmware).unwrap();
        assert!(report.bootable);
        assert!(machine.is_running);
    }

    #[test]
    fn fast_forward_countdown_matches_interpreter() {
        let mut slow = emulator::Machine::new();
        let mut fast = emulator::Machine::new();
        // PRAM: 0x100: SUBS r0, #1; NOP; BPL 0x100; B .
        let code: [u8; 8] = [0x40, 0x1e, 0x00, 0xbf, 0xfc, 0xd5, 0xfe, 0xe7];
        for m in [&mut slow, &mut fast] {
            m.bus.pram.data[0x100..0x108].copy_from_slice(&code);
            m.bus.pram.loaded = true;
            m.cpu.regs.pc = 0x100;
            m.cpu.regs.r[0] = 50_000;
            m.cpu.nvic.syst_rvr = 95_999;
            m.cpu.nvic.syst_cvr = 95_999;
            m.cpu.nvic.syst_csr = 1; // enabled, no IRQ
            m.is_running = true;
        }
        while slow.cpu.cycles < 150_000 {
            slow.step();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        fast.run_for_cycles(150_000, deadline);

        assert_eq!(fast.cpu.cycles, slow.cpu.cycles);
        assert_eq!(fast.cpu.regs.r[0], slow.cpu.regs.r[0]);
        assert_eq!(fast.cpu.regs.pc, slow.cpu.regs.pc);
    }

    #[test]
    fn fast_forward_te_wait_advances_to_edge() {
        let mut machine = emulator::Machine::new();
        machine.periph.xip.base = 0x6001_1000;
        // Phase 1 at 0x1000_0100: MOVS r0,#26; BL +0x20; CBZ r0,+8; NOP; B -10
        let loop_bytes: [u8; 16] = [
            0x1a, 0x20, 0x00, 0xf0, 0x0e, 0xf8, 0x10, 0xb1, 0x00, 0xbf, 0xf9, 0xe7, 0x00, 0xbf,
            0x1a, 0x20,
        ];
        let off = machine.periph.xip.flash_offset(0x100);
        machine.bus.flash.data[off..off + 16].copy_from_slice(&loop_bytes);
        machine.cpu.regs.pc = 0x1000_0100;
        machine.periph.port1.direction = 0;
        machine.periph.port1.entrees = 0xFFFF_FFFF; // TE (pin 10) is HIGH
        machine.is_running = true;

        let skipped = machine
            .cpu
            .try_fast_forward(&mut machine.bus, &mut machine.periph, 2_000_000);
        assert_eq!(skipped, emulator::peripherals::gpio_port::TE_DEMI_PERIODE);
        assert_eq!(
            machine.periph.port1.entrees & (1 << emulator::peripherals::gpio_port::TE_PIN),
            0
        );
    }

    #[test]
    fn tone_synthesis_generates_exact_48khz_samples() {
        let mut audio = AudioState::new();
        // 10 ms of silence at 48 kHz = 480 zero samples.
        push_tone_samples(&mut audio, 0.0, 96_000_000 / 100);
        assert_eq!(audio.pcm.len(), 480);
        assert!(audio.pcm.iter().all(|&s| s == 0));

        // 10 ms tone at 1000 Hz = 480 square-wave samples.
        audio.pcm.clear();
        push_tone_samples(&mut audio, 1000.0, 96_000_000 / 100);
        assert_eq!(audio.pcm.len(), 480);
        assert!(audio.pcm.iter().any(|&s| s == AUDIO_AMPLITUDE));
        assert!(audio.pcm.iter().any(|&s| s == -AUDIO_AMPLITUDE));
    }
}
