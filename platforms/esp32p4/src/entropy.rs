//! Spec 00, Behaviour: the RNG's SAR ADC noise source, which ESP-IDF's bootloader turns off (spec
//! 00, External evidence); spec 03, Boundaries & constraints: the check that it is on before a seed
//! is drawn.

use core::fmt;

use esp_idf_svc::sys::{DR_REG_HPPERIPH1_BASE, DR_REG_LPPERIPH_BASE};

pub fn enable() {
    // SAFETY: holds ESP-IDF's RCC lock, which its drivers hold to write the shared clock and reset
    // registers `bootloader_random_enable` writes without it (spec 00, External evidence).
    #[expect(unsafe_code, reason = "an ESP-IDF call esp-idf-svc does not wrap")]
    unsafe {
        esp_idf_svc::sys::periph_rcc_enter();
        esp_idf_svc::sys::bootloader_random_enable();
        esp_idf_svc::sys::periph_rcc_exit();
    }
}

// Register blocks on the P4 (spec 03, External evidence).
const HP_SYS_CLKRST: u32 = DR_REG_HPPERIPH1_BASE + 0x2_6000;
const LPPERI: u32 = DR_REG_LPPERIPH_BASE;
const ADC: u32 = DR_REG_HPPERIPH1_BASE + 0x1_e000;
const LP_ADC: u32 = DR_REG_LPPERIPH_BASE + 0x7000;

/// A clock gate the source needs on, in a clock and reset controller's registers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Clock {
    Adc,
    AdcApb,
    LpAdc,
}

/// A field `bootloader_random_enable` sets, in the ADC's or `LP_ADC`'s registers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field {
    /// `sar_clk_gated`.
    ControllerClock,
    /// `sar1_dig_force`.
    Sar1Digital,
    /// `xpd_sar1_force`.
    Sar1Power,
    /// `timer_en`.
    Timer,
    /// `timer_sel`.
    TimerSelect,
}

/// Where a field sits and the value that means on (spec 03, External evidence).
struct Place {
    register: u32,
    shift: u32,
    mask: u32,
    on: u32,
}

impl Place {
    const fn bit(register: u32, shift: u32) -> Self {
        Self {
            register,
            shift,
            mask: 1,
            on: 1,
        }
    }

    /// The field's value if it is not on. Precondition: the register's block is clocked.
    fn off(&self) -> Option<u32> {
        // SAFETY: `register` is one of spec 03's six aligned, mapped registers (External evidence),
        // clocked as the precondition says (Boundaries & constraints); reading changes nothing.
        #[expect(unsafe_code, reason = "a register read esp-idf-svc does not wrap")]
        let word = unsafe { core::ptr::read_volatile(self.register as usize as *const u32) };
        let value = (word >> self.shift) & self.mask;
        (value != self.on).then_some(value)
    }
}

impl Clock {
    const ALL: [Self; 3] = [Self::Adc, Self::AdcApb, Self::LpAdc];

    /// Its value if it is not on; ESP-IDF reads and writes its register with no gate of its own
    /// set first (spec 03, External evidence).
    fn off(self) -> Option<u32> {
        match self {
            Self::Adc => Place::bit(HP_SYS_CLKRST + 0xa0, 0),
            Self::AdcApb => Place::bit(HP_SYS_CLKRST + 0x1c, 5),
            Self::LpAdc => Place::bit(LPPERI, 23),
        }
        .off()
    }
}

/// The ADC's APB and `LP_ADC` clock gates read on, so the fields' registers can be read.
struct Clocked(());

impl Field {
    const ALL: [Self; 5] = [
        Self::ControllerClock,
        Self::Sar1Digital,
        Self::Sar1Power,
        Self::Timer,
        Self::TimerSelect,
    ];

    fn off(self, _: &Clocked) -> Option<u32> {
        match self {
            Self::ControllerClock => Place::bit(ADC, 5),
            Self::Sar1Digital => Place::bit(LP_ADC + 0x10, 31),
            Self::Sar1Power => Place {
                register: ADC,
                shift: 26,
                mask: 3,
                on: 3,
            },
            Self::Timer => Place::bit(ADC + 0x4, 24),
            Self::TimerSelect => Place::bit(ADC + 0x4, 11),
        }
        .off()
    }
}

/// A clock or field that does not read as on, and what it reads.
#[derive(Debug)]
pub enum Wrong {
    Clock { clock: Clock, value: u32 },
    Field { field: Field, value: u32 },
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clock { clock, value } => write!(f, "clock {clock:?} reads {value}"),
            Self::Field { field, value } => write!(f, "{field:?} reads {value}"),
        }
    }
}

/// Why the source reads off: at least one clock or field, and none of the fields when the ADC's
/// APB or `LP_ADC` clock gate is among them.
#[derive(Debug)]
pub struct Off {
    first: Wrong,
    rest: Vec<Wrong>,
}

impl fmt::Display for Off {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the RNG's SAR ADC entropy source is off: {}", self.first)?;
        self.rest
            .iter()
            .try_for_each(|wrong| write!(f, ", {wrong}"))
    }
}

impl std::error::Error for Off {}

/// Whether every clock and field reads as `bootloader_random_enable` leaves it, and the `LP_ADC`
/// clock gate as it is at reset.
pub fn check() -> Result<(), Off> {
    let clocks: Vec<Wrong> = Clock::ALL
        .into_iter()
        .filter_map(|clock| clock.off().map(|value| Wrong::Clock { clock, value }))
        .collect();
    let gated = clocks.iter().any(|wrong| {
        matches!(
            wrong,
            Wrong::Clock {
                clock: Clock::AdcApb | Clock::LpAdc,
                ..
            }
        )
    });
    let clocked = (!gated).then_some(Clocked(()));
    let fields = clocked.iter().flat_map(|clocked| {
        Field::ALL.into_iter().filter_map(|field| {
            field
                .off(clocked)
                .map(|value| Wrong::Field { field, value })
        })
    });
    let mut wrong = clocks.into_iter().chain(fields);
    wrong.next().map_or(Ok(()), |first| {
        Err(Off {
            first,
            rest: wrong.collect(),
        })
    })
}
