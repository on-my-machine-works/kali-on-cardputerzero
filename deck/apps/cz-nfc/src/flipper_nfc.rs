pub use cz_cap::nfc_fmt::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::an10833::{NfcProtocol, NfcTag};

    #[test]
    fn round_trips_ntag_and_felica() {
        let ntag = NfcTag {
            protocol: NfcProtocol::NfcA,
            card_type: "NTAG215".into(),
            uid: vec![0x04, 0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6],
            atqa: Some([0x44, 0x00]),
            sak: Some(0x00),
            pages: vec![[0x04, 0xA1, 0xB2, 0x00], [0xC3, 0xD4, 0xE5, 0xF6]],
            pages_total: 135,
            ..Default::default()
        };
        let txt = format_flipper_nfc(&ntag);
        assert!(txt.contains("Filetype: Flipper NFC device"));
        let parsed = parse_flipper_nfc(&txt).unwrap();
        assert_eq!(parsed.uid, ntag.uid);
        assert_eq!(parsed.atqa, Some([0x44, 0x00]));
        assert_eq!(parsed.pages_total, 135);

        let (id7, pt_a) = build_pt_a_memory(&ntag.uid, [0x44, 0x00], 0x00).unwrap();
        assert!(id7);
        assert_eq!(&pt_a[0..7], &ntag.uid[..]);
        assert_eq!(
            (pt_a[10], pt_a[11], pt_a[12], pt_a[13]),
            (0x44, 0x00, 0x04, 0x00)
        );

        let idm = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        let pmm = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let felica = NfcTag {
            protocol: NfcProtocol::NfcF,
            card_type: "FeliCa".into(),
            uid: idm.to_vec(),
            idm: Some(idm),
            pmm: Some(pmm),
            ..Default::default()
        };
        let f_parsed = parse_flipper_nfc(&format_flipper_nfc(&felica)).unwrap();
        assert_eq!(f_parsed.protocol, NfcProtocol::NfcF);
        assert_eq!(f_parsed.idm, Some(idm));
        assert_eq!(f_parsed.pmm, Some(pmm));
        let pt_f = build_pt_f_memory(&idm, &pmm);
        assert_eq!(pt_f[2], 0x01);
        assert_eq!(&pt_f[3..11], &idm);
        assert_eq!(&pt_f[11..19], &pmm);
    }

    #[test]
    fn parses_external_flipper_v4_edge_cases() {
        let raw_ntag = "\
# Flipper Zero NTAG215 dump
filetype: Flipper NFC device
Version: 4
Device type: NTAG/Ultralight
UID: 04 a1 b2 c3 d4 e5 80
ATQA: 44 00
SAK: 00
Data format version: 2
NTAG/Ultralight type: NTAG215
Pages total: 135
Pages read: 2
Page 0: 04 a1 b2 9f
Page 1: ?? ?? e5 f6
";
        let tag = parse_flipper_nfc(raw_ntag).unwrap();
        assert_eq!(tag.card_type, "NTAG215");
        assert_eq!(tag.pages.len(), 2);
        assert_eq!(tag.pages[1], [0x00, 0x00, 0xE5, 0xF6]);
        let rt = format_flipper_nfc(&tag);
        assert!(rt.contains("Device type: NTAG/Ultralight"));
        assert!(rt.contains("NTAG/Ultralight type: NTAG215"));
        assert_eq!(parse_flipper_nfc(&rt).unwrap().card_type, "NTAG215");

        let raw_felica = "\
Filetype: Flipper NFC device
Version: 4
Device type: FeliCa
Manufacture id: 01 2E 45 67 89 AB CD EF
Manufacture parameter: 00 11 22 33 44 55 66 77
";
        let f = parse_flipper_nfc(raw_felica).unwrap();
        assert_eq!(f.protocol, NfcProtocol::NfcF);
        assert_eq!(
            f.idm,
            Some([0x01, 0x2E, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF])
        );
        assert_eq!(
            f.pmm,
            Some([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77])
        );
        assert!(f.emulatable());

        let raw_uid = "\
Filetype: Flipper NFC device
Version: 4
Device type: UID
UID: DE AD BE EF
";
        let u = parse_flipper_nfc(raw_uid).unwrap();
        assert_eq!(u.protocol, NfcProtocol::NfcA);
        assert_eq!(u.uid, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        assert!(u.emulatable());
    }
}
