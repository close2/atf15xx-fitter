//! Open-source place-and-route fitter for Microchip/Atmel ATF15xx CPLDs.

/// Supported ATF15xx AS-series device densities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceFamily {
    Atf1502As,
    Atf1504As,
    Atf1508As,
}

impl DeviceFamily {
    pub const fn macrocell_count(self) -> usize {
        match self {
            Self::Atf1502As => 32,
            Self::Atf1504As => 64,
            Self::Atf1508As => 128,
        }
    }

    pub const fn logic_block_count(self) -> usize {
        self.macrocell_count() / 16
    }
}

#[cfg(test)]
mod tests {
    use super::DeviceFamily;

    #[test]
    fn device_counts() {
        assert_eq!(DeviceFamily::Atf1502As.macrocell_count(), 32);
        assert_eq!(DeviceFamily::Atf1504As.macrocell_count(), 64);
        assert_eq!(DeviceFamily::Atf1508As.macrocell_count(), 128);
        assert_eq!(DeviceFamily::Atf1508As.logic_block_count(), 8);
    }
}
