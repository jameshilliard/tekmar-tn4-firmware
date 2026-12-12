//! The six stock active-low indicators; never configure a tN4 driver pin here.
use super::{
    PCONP, PINSEL0,
    lpc2146::{
        PRESCALE_MICROSECONDS,
        gpio::{CLR, FIO0, FIO1, MASK, PIN, SET},
        timer,
    },
    read, write,
};
use tekmar_tn4_firmware::hardware::BOARD;
use tekmar_tn4_firmware::onboard_test::{Notice, OnboardTest, PanelInputs, PanelNotices};
use tekmar_tn4_firmware::tn4::PORT_COUNT;

const SCS: usize = super::lpc2146::gpio::SYSTEM_CONTROLS;
const PINSEL2: usize = 0xe002_c014;
const FAST_GPIO_BOTH_PORTS: u32 = 3;
const PANEL_INPUT_MUX: u32 = (if BOARD.has_test_button() { 3 << 28 } else { 0 })
    | if BOARD.has_reporting_dip() {
        3 << 14
    } else {
        0
    };
const TRACE_ENABLE: u32 = 1 << 3;
pub(super) const DIP_INPUT: u8 = 1;
const TEST_INPUT: u8 = 1 << 1;
const LED_COUNT: usize = PINS.len();
const ALL_LEDS: u8 = (1 << LED_COUNT) - 1;
const ACTIVITY_HOLD_US: u32 = 60_000_000;
const PWM_OUTPUT_CONTROL: usize = 0x4c;
const BUTTON: u32 = 1 << 14;
// Do not claim, drive, or interpret P0.7 on early boards.
const DIP_PIN: u32 = 1 << 7;
const PANEL_PINS: u32 = (if BOARD.has_test_button() { BUTTON } else { 0 })
    | if BOARD.has_reporting_dip() {
        DIP_PIN
    } else {
        0
    };
const PINS: &[u32] = BOARD.panel_leds();
const PWM: usize = 0xe001_4000;
const PWM_POWER: u32 = 1 << 5;
const STEP_US: u32 = 500_000;

fn pins(logical: u8) -> u32 {
    let mut value = 0;
    for (i, pin) in PINS.iter().enumerate() {
        if logical & (1 << i) != 0 {
            value |= 1 << pin;
        }
    }
    value
}

fn inputs() -> u8 {
    let low = !read(FIO0 + PIN);
    u8::from(BOARD.has_reporting_dip() && low & DIP_PIN != 0)
        | (u8::from(BOARD.has_test_button() && low & BUTTON != 0) << 1)
}

pub(crate) fn now() -> u32 {
    read(PWM + timer::COUNTER)
}

pub struct Panel {
    #[cfg(feature = "485")]
    host: host485::Panel,
    saved_scs: u32,
    saved_mux: u32,
    saved_mux2: u32,
    saved_dir0: u32,
    saved_dir1: u32,
    saved_mask0: u32,
    saved_mask1: u32,
    saved_power: u32,
    inputs: PanelInputs,
    boot: u8,
    presses: u32,
    dip_changes: u32,
    test_start: Option<u32>,
    sequence: OnboardTest,
    notices: PanelNotices,
    activity: [Option<u32>; PORT_COUNT],
    lit: u8,
}

impl Panel {
    pub fn init() -> Self {
        let saved_scs = read(SCS);
        let saved_mux = read(PINSEL0);
        let saved_mux2 = read(PINSEL2);
        let saved_power = read(PCONP);
        write(SCS, saved_scs | FAST_GPIO_BOTH_PORTS);
        let saved_dir0 = read(FIO0);
        let saved_dir1 = read(FIO1);
        let saved_mask0 = read(FIO0 + MASK);
        let saved_mask1 = read(FIO1 + MASK);
        write(FIO0, saved_dir0 & !PANEL_PINS);
        write(PINSEL0, read(PINSEL0) & !PANEL_INPUT_MUX);
        write(FIO0 + MASK, read(FIO0 + MASK) & !PANEL_PINS);
        let leds = pins(ALL_LEDS);
        write(FIO1 + MASK, read(FIO1 + MASK) & !leds);
        write(FIO1 + SET, leds); // preload inactive before enabling GPIO output
        write(PINSEL2, read(PINSEL2) & !TRACE_ENABLE); // leave JTAG alone
        write(FIO1, read(FIO1) | leds);

        // Free-running timebase independent of the two tN4 capture timers.
        write(PCONP, read(PCONP) | PWM_POWER);
        write(PWM + timer::CONTROL, timer::RESET);
        write(PWM + timer::MATCH_CONTROL, 0);
        write(PWM + PWM_OUTPUT_CONTROL, 0); // no PWM outputs
        write(PWM + timer::PRESCALE, PRESCALE_MICROSECONDS);
        write(PWM + timer::CONTROL, timer::ENABLE);
        let boot = inputs();
        Self {
            #[cfg(feature = "485")]
            host: host485::Panel::init(),
            saved_scs,
            saved_mux,
            saved_mux2,
            saved_dir0,
            saved_dir1,
            saved_mask0,
            saved_mask1,
            saved_power,
            inputs: PanelInputs::new(now(), boot),
            boot,
            presses: 0,
            dip_changes: 0,
            test_start: None,
            sequence: OnboardTest::default(),
            notices: PanelNotices::default(),
            activity: [None; PORT_COUNT],
            lit: 0,
        }
    }

    fn show(&mut self, new: u8) {
        if new != self.lit {
            write(FIO1 + SET, pins(self.lit & !new));
            write(FIO1 + CLR, pins(new & !self.lit));
            self.lit = new;
        }
    }

    pub fn start_test(&mut self) {
        self.test_start = Some(now());
        self.show(1);
    }

    #[cfg(feature = "485")]
    pub fn indicator(&self, system: bool, on: bool) {
        self.host.indicator(system, on);
    }

    #[cfg(feature = "485")]
    pub fn contact(&self, channel: u8) -> Option<bool> {
        self.host.contact(channel)
    }

    #[cfg(feature = "485")]
    pub fn stock_report(&mut self) -> Option<tekmar_tn4_firmware::trpc::Reply> {
        self.host.report()
    }

    pub fn observe(&mut self, port: usize) {
        if let Some(seen) = self.activity.get_mut(port) {
            *seen = Some(now());
        }
    }

    pub fn reset_sequence(&mut self) {
        self.sequence = OnboardTest::default();
        self.notices = PanelNotices::default();
    }

    pub fn take_notice(&mut self) -> Option<Notice> {
        self.notices.pop_oldest()
    }

    pub fn poll_at(&mut self, time: u32) {
        let Some(changed) = self.inputs.sample(time, inputs) else {
            return;
        };
        let stable = self.inputs.stable();
        #[cfg(feature = "485")]
        self.host.poll(time);
        if changed & DIP_INPUT != 0 {
            self.dip_changes = self.dip_changes.saturating_add(1);
        }
        let pressed = changed & stable & TEST_INPUT != 0;
        if pressed {
            self.presses = self.presses.saturating_add(1);
        }
        self.sequence
            .poll(time, pressed, stable & DIP_INPUT != 0, |notice| {
                self.notices.publish(notice)
            });
        let mut mask = u8::from(self.sequence.indicator(time)) << PORT_COUNT;
        for (port, seen) in self.activity.iter_mut().enumerate() {
            if seen.is_some_and(|at| time.wrapping_sub(at) < ACTIVITY_HOLD_US) {
                mask |= 1 << port;
            } else {
                *seen = None;
            }
        }
        if let Some(at) = self.test_start {
            let step = time.wrapping_sub(at) / STEP_US;
            if step < LED_COUNT as u32 {
                mask = 1 << step;
            } else {
                self.test_start = None;
            }
        }
        self.show(mask & ALL_LEDS);
    }

    pub fn reporting_at_boot(&self) -> bool {
        self.boot & DIP_INPUT != 0
    }

    pub fn report(&self) -> [u8; tekmar_tn4_firmware::diagnostics::PANEL_BYTES] {
        let pin_state = !read(FIO1 + PIN);
        let mut actual = 0;
        for (i, pin) in PINS.iter().enumerate() {
            if pin_state & (1 << pin) != 0 {
                actual |= 1 << i;
            }
        }
        tekmar_tn4_firmware::diagnostics::panel(
            [u32::from(self.boot), u32::from(self.inputs.stable())],
            [self.presses, self.dip_changes],
            [
                u32::from(self.lit),
                actual,
                u32::from(self.test_start.is_some()),
            ],
        )
    }

    pub fn stop(&mut self) {
        #[cfg(feature = "485")]
        self.host.stop();
        self.show(0);
        write(PWM + timer::CONTROL, 0);
        write(
            PCONP,
            (read(PCONP) & !PWM_POWER) | (self.saved_power & PWM_POWER),
        );
        write(
            FIO1,
            (read(FIO1) & !pins(ALL_LEDS)) | (self.saved_dir1 & pins(ALL_LEDS)),
        );
        write(FIO0 + MASK, self.saved_mask0);
        write(FIO1 + MASK, self.saved_mask1);
        write(PINSEL2, self.saved_mux2);
        write(PINSEL0, self.saved_mux);
        write(
            FIO0,
            (read(FIO0) & !PANEL_PINS) | (self.saved_dir0 & PANEL_PINS),
        );
        // The ROM autobaud routine must regain the GPIO interface it started with.
        write(SCS, self.saved_scs);
    }
}

#[cfg(feature = "485")]
mod host485;
