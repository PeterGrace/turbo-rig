use proptest::prelude::*;
use turbo_rig_core::tools::sanitize::OutputSanitizer;

#[test]
fn every_partition_of_csi_and_osc_strips_controls() {
    for (input, expected) in [
        (b"a\x1b[31mb".as_slice(), "ab"),
        (b"x\x1b]x\x07y".as_slice(), "xy"),
        ("é\x1b(Bx".as_bytes(), "éx"),
    ] {
        for mask in 0usize..(1usize << (input.len() - 1)) {
            let mut sanitizer = OutputSanitizer::default();
            let mut result = String::new();
            let mut start = 0;
            for i in 1..input.len() {
                if mask & (1 << (i - 1)) != 0 {
                    result.push_str(&sanitizer.push(&input[start..i]));
                    start = i;
                }
            }
            result.push_str(&sanitizer.push(&input[start..]));
            result.push_str(&sanitizer.finish());
            assert_eq!(result, expected);
        }
    }
}

proptest! {
    #[test]
    fn strips_controls_across_arbitrary_chunks(cuts in proptest::collection::vec(1usize..8, 0..40)) {
        let input = "aé\x1b[31mred\x1b[0m\x1b]0;hidden\x07\t終\n".as_bytes();
        let mut sanitizer = OutputSanitizer::default();
        let mut actual = String::new();
        let mut pos = 0;
        for n in cuts {
            let end = (pos + n).min(input.len());
            actual.push_str(&sanitizer.push(&input[pos..end]));
            pos = end;
        }
        actual.push_str(&sanitizer.push(&input[pos..]));
        actual.push_str(&sanitizer.finish());
        prop_assert_eq!(&actual, "aéred\t終\n");
        prop_assert!(actual.chars().all(|c| !c.is_control() || c == '\n' || c == '\t'));
    }
}
