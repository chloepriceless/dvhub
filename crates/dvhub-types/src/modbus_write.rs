//! Schreibende Modbus-Funktionscodes – eine Quelle für die Nur-Lesen-Sperre im Transport (`dvhub-io`) und für den
//! Lese-Modus des Kerns (`dvhub-kern`), die beide nicht voneinander abhängen dürfen.

/// Modbus-Funktionscodes, die den Zustand der Anlage verändern (Node `MODBUS_WRITE_FUNCTION_CODES`).
pub const MODBUS_WRITE_FUNCTION_CODES: [u8; 6] = [5, 6, 15, 16, 22, 23];
/// Byte-Position des Funktionscodes im Modbus/TCP-Rahmen (nach dem MBAP-Kopf).
pub const MODBUS_FC_OFFSET: usize = 7;

/// Schreibender Funktionscode eines fertigen Modbus/TCP-Rahmens, sonst `None` (Node `modbusWriteFunctionCode`).
pub fn modbus_write_function_code(frame: &[u8]) -> Option<u8> {
    let fc = *frame.get(MODBUS_FC_OFFSET)?;
    MODBUS_WRITE_FUNCTION_CODES.contains(&fc).then_some(fc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schreib_fc_im_rahmen() {
        let mut f = [0u8, 1, 0, 0, 0, 6, 100, 3, 0, 1, 0, 1];
        assert_eq!(modbus_write_function_code(&f), None);
        for fc in [5u8, 6, 15, 16, 22, 23] {
            f[7] = fc;
            assert_eq!(modbus_write_function_code(&f), Some(fc));
        }
        for fc in [0u8, 1, 2, 3, 4, 7, 8, 17, 24, 43, 255] {
            f[7] = fc;
            assert_eq!(modbus_write_function_code(&f), None, "fc={fc}");
        }
        assert_eq!(modbus_write_function_code(&[0u8; 7]), None, "zu kurzer Rahmen (7 Byte)");
        assert_eq!(modbus_write_function_code(&[]), None);
        let mut g = [0u8; 8];
        g[7] = 16;
        assert_eq!(modbus_write_function_code(&g), Some(16), "genau 8 Byte genügen");
    }
}
