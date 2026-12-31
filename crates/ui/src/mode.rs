//! Spec 01, Screens: the device's mode and local currency, and the byte NVS keeps each as.

use core::fmt;

/// A byte NVS holds that is no known choice.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("unknown code {0}")]
pub struct UnknownCode(pub u8);

/// Whether the board is a shop's till or one person's wallet.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DeviceMode {
    Merchant,
    #[default]
    Personal,
}

impl From<DeviceMode> for u8 {
    fn from(mode: DeviceMode) -> Self {
        match mode {
            DeviceMode::Merchant => 1,
            DeviceMode::Personal => 2,
        }
    }
}

impl TryFrom<u8> for DeviceMode {
    type Error = UnknownCode;

    fn try_from(code: u8) -> Result<Self, UnknownCode> {
        match code {
            1 => Ok(Self::Merchant),
            2 => Ok(Self::Personal),
            unknown => Err(UnknownCode(unknown)),
        }
    }
}

impl fmt::Display for DeviceMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Merchant => "Shop Till",
            Self::Personal => "Personal",
        })
    }
}

/// Whether a shop till's status screen shows its amounts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BalanceDisplay {
    Hidden,
    #[default]
    Shown,
}

impl BalanceDisplay {
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Hidden => Self::Shown,
            Self::Shown => Self::Hidden,
        }
    }
}

impl From<BalanceDisplay> for u8 {
    fn from(balance: BalanceDisplay) -> Self {
        match balance {
            BalanceDisplay::Hidden => 1,
            BalanceDisplay::Shown => 0,
        }
    }
}

impl TryFrom<u8> for BalanceDisplay {
    type Error = UnknownCode;

    fn try_from(code: u8) -> Result<Self, UnknownCode> {
        match code {
            0 => Ok(Self::Shown),
            1 => Ok(Self::Hidden),
            unknown => Err(UnknownCode(unknown)),
        }
    }
}

/// The currency amounts are local to, or none beside sats.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Currency {
    Aud,
    Cad,
    Eur,
    Gbp,
    Jpy,
    Krw,
    #[default]
    Sats,
    Usd,
}

impl From<Currency> for u8 {
    fn from(currency: Currency) -> Self {
        match currency {
            Currency::Aud => 7,
            Currency::Cad => 6,
            Currency::Eur => 2,
            Currency::Gbp => 4,
            Currency::Jpy => 5,
            Currency::Krw => 3,
            Currency::Sats => 0,
            Currency::Usd => 1,
        }
    }
}

impl TryFrom<u8> for Currency {
    type Error = UnknownCode;

    fn try_from(code: u8) -> Result<Self, UnknownCode> {
        match code {
            0 => Ok(Self::Sats),
            1 => Ok(Self::Usd),
            2 => Ok(Self::Eur),
            3 => Ok(Self::Krw),
            4 => Ok(Self::Gbp),
            5 => Ok(Self::Jpy),
            6 => Ok(Self::Cad),
            7 => Ok(Self::Aud),
            unknown => Err(UnknownCode(unknown)),
        }
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Aud => "AUD",
            Self::Cad => "CAD",
            Self::Eur => "EUR",
            Self::Gbp => "GBP",
            Self::Jpy => "JPY",
            Self::Krw => "KRW",
            Self::Sats => "Sats",
            Self::Usd => "USD",
        })
    }
}

/// Whether a shop till's customer-facing receive QR and amount are rotated 180 degrees.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum QrOrientation {
    Flipped,
    #[default]
    Normal,
}

impl QrOrientation {
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Flipped => Self::Normal,
            Self::Normal => Self::Flipped,
        }
    }
}

impl From<QrOrientation> for u8 {
    fn from(orientation: QrOrientation) -> Self {
        match orientation {
            QrOrientation::Flipped => 1,
            QrOrientation::Normal => 0,
        }
    }
}

impl TryFrom<u8> for QrOrientation {
    type Error = UnknownCode;

    fn try_from(code: u8) -> Result<Self, UnknownCode> {
        match code {
            0 => Ok(Self::Normal),
            1 => Ok(Self::Flipped),
            unknown => Err(UnknownCode(unknown)),
        }
    }
}

/// One setting a person chose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Preference {
    Balance(BalanceDisplay),
    Currency(Currency),
    Mode(DeviceMode),
    QrOrientation(QrOrientation),
}

/// Every setting as the board holds it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Preferences {
    pub balance: BalanceDisplay,
    pub currency: Currency,
    pub mode: DeviceMode,
    pub qr: QrOrientation,
}

impl Preferences {
    /// Whether amounts are taken in a local currency: on a shop till whose currency is not sats.
    #[must_use]
    pub fn takes_fiat(self) -> bool {
        self.mode == DeviceMode::Merchant && self.currency != Currency::Sats
    }

    #[must_use]
    pub const fn with(self, preference: Preference) -> Self {
        match preference {
            Preference::Balance(balance) => Self { balance, ..self },
            Preference::Currency(currency) => Self { currency, ..self },
            Preference::Mode(mode) => Self { mode, ..self },
            Preference::QrOrientation(qr) => Self { qr, ..self },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mode_keeps_its_byte() {
        let codes = [(1, DeviceMode::Merchant), (2, DeviceMode::Personal)];
        for (code, mode) in codes {
            assert_eq!(u8::from(mode), code);
            assert_eq!(DeviceMode::try_from(code), Ok(mode));
        }
    }

    #[test]
    fn each_balance_display_keeps_its_byte() {
        let codes = [(0, BalanceDisplay::Shown), (1, BalanceDisplay::Hidden)];
        for (code, balance) in codes {
            assert_eq!(u8::from(balance), code);
            assert_eq!(BalanceDisplay::try_from(code), Ok(balance));
        }
        for code in [2, 255] {
            assert_eq!(BalanceDisplay::try_from(code), Err(UnknownCode(code)));
        }
    }

    #[test]
    fn each_currency_keeps_its_byte() {
        let codes = [
            (0, Currency::Sats),
            (1, Currency::Usd),
            (2, Currency::Eur),
            (3, Currency::Krw),
            (4, Currency::Gbp),
            (5, Currency::Jpy),
            (6, Currency::Cad),
            (7, Currency::Aud),
        ];
        for (code, currency) in codes {
            assert_eq!(u8::from(currency), code);
            assert_eq!(Currency::try_from(code), Ok(currency));
        }
    }

    #[test]
    fn a_byte_past_the_choices_is_refused_with_the_byte() {
        for code in [0, 3, 255] {
            assert_eq!(DeviceMode::try_from(code), Err(UnknownCode(code)));
        }
        for code in [8, 255] {
            assert_eq!(Currency::try_from(code), Err(UnknownCode(code)));
        }
    }

    #[test]
    fn a_board_that_chose_nothing_is_personal_in_sats() {
        assert_eq!(
            Preferences::default(),
            Preferences {
                balance: BalanceDisplay::Shown,
                currency: Currency::Sats,
                mode: DeviceMode::Personal,
                qr: QrOrientation::Normal,
            }
        );
    }

    #[test]
    fn a_preference_changes_only_its_own_setting() {
        let eur = Preferences::default().with(Preference::Currency(Currency::Eur));
        let till = eur.with(Preference::Mode(DeviceMode::Merchant));
        assert_eq!(
            till,
            Preferences {
                balance: BalanceDisplay::Shown,
                currency: Currency::Eur,
                mode: DeviceMode::Merchant,
                qr: QrOrientation::Normal,
            }
        );
        assert_eq!(
            till.with(Preference::Balance(BalanceDisplay::Hidden)),
            Preferences {
                balance: BalanceDisplay::Hidden,
                ..till
            }
        );
        assert_eq!(
            till.with(Preference::QrOrientation(QrOrientation::Flipped)),
            Preferences {
                qr: QrOrientation::Flipped,
                ..till
            }
        );
        assert_eq!(QrOrientation::try_from(0), Ok(QrOrientation::Normal));
        assert_eq!(QrOrientation::try_from(1), Ok(QrOrientation::Flipped));
        assert_eq!(QrOrientation::try_from(2), Err(UnknownCode(2)));
        assert_eq!(u8::from(QrOrientation::Normal), 0);
        assert_eq!(u8::from(QrOrientation::Flipped), 1);
    }
}
