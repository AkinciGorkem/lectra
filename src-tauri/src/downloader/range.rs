use std::collections::BTreeSet;

use crate::error::{AppError, AppResult};

pub const MAX_SECTION_RANGE_SPAN: u32 = 10_000;

/// Parses comma-separated 1-based section numbers and inclusive ranges (e.g. `"1, 3-5, 8"`)
/// into a deduplicated, ascending list of section indices.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` if the input is empty, contains non-numeric or zero indices,
/// malformed or inverted ranges, or exceeds `MAX_SECTION_RANGE_SPAN` total sections.
pub fn parse_section_ranges(input: &str) -> AppResult<Vec<u32>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(
            "section range must not be empty".to_string(),
        ));
    }

    let mut sections = BTreeSet::new();

    for raw_segment in trimmed.split(',') {
        let segment = raw_segment.trim();
        if segment.is_empty() {
            return Err(AppError::InvalidInput(format!(
                "invalid empty segment in section range '{input}'"
            )));
        }

        if let Some((start_raw, end_raw)) = segment.split_once('-') {
            if end_raw.contains('-') {
                return Err(AppError::InvalidInput(format!(
                    "malformed range segment '{segment}'"
                )));
            }

            let start = parse_positive_section(start_raw, segment)?;
            let end = parse_positive_section(end_raw, segment)?;

            if start > end {
                return Err(AppError::InvalidInput(format!(
                    "inverted section range '{segment}': start {start} exceeds end {end}"
                )));
            }

            let span = u64::from(end) - u64::from(start) + 1;
            if span > u64::from(MAX_SECTION_RANGE_SPAN) {
                return Err(AppError::InvalidInput(format!(
                    "section range '{segment}' spans {span} sections, exceeding limit of {MAX_SECTION_RANGE_SPAN}"
                )));
            }

            for idx in start..=end {
                sections.insert(idx);
                if sections.len() > MAX_SECTION_RANGE_SPAN as usize {
                    return Err(AppError::InvalidInput(format!(
                        "total sections selected exceeds limit of {MAX_SECTION_RANGE_SPAN}"
                    )));
                }
            }
        } else {
            let value = parse_positive_section(segment, segment)?;
            sections.insert(value);
            if sections.len() > MAX_SECTION_RANGE_SPAN as usize {
                return Err(AppError::InvalidInput(format!(
                    "total sections selected exceeds limit of {MAX_SECTION_RANGE_SPAN}"
                )));
            }
        }
    }

    Ok(sections.into_iter().collect())
}

fn parse_positive_section(raw: &str, segment: &str) -> AppResult<u32> {
    let token = raw.trim();
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::InvalidInput(format!(
            "non-numeric section index in '{segment}'"
        )));
    }
    let value = token.parse::<u32>().map_err(|_| {
        AppError::InvalidInput(format!("section index out of bounds in '{segment}'"))
    })?;
    if value == 0 {
        return Err(AppError::InvalidInput(format!(
            "section index must be >= 1 in '{segment}'"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_sections_overlapping_ranges_and_unsorted_duplicates() {
        assert_eq!(parse_section_ranges("4").unwrap(), vec![4]);
        assert_eq!(parse_section_ranges("1, 9, 2").unwrap(), vec![1, 2, 9]);
        assert_eq!(
            parse_section_ranges("5-7, 1, 3-5").unwrap(),
            vec![1, 3, 4, 5, 6, 7]
        );
        assert_eq!(
            parse_section_ranges("1, 3-5, 8").unwrap(),
            vec![1, 3, 4, 5, 8]
        );
        assert_eq!(
            parse_section_ranges(" 5, 2, 2 , 1 - 3, 3-3 ").unwrap(),
            vec![1, 2, 3, 5]
        );
        assert_eq!(
            parse_section_ranges("1-10000").unwrap().len(),
            MAX_SECTION_RANGE_SPAN as usize
        );
    }

    #[test]
    fn rejects_empty_zero_non_numeric_inverted_and_huge_ranges() {
        for invalid in [
            "",
            "   ",
            "0",
            "0-3",
            "1,,2",
            "1,",
            ",1",
            "abc",
            "1-a",
            "-1",
            "1-2-3",
            "5-3",
            "1-10001",
            "1-6000, 6001-10001",
            "99999999999999",
        ] {
            let err = parse_section_ranges(invalid).unwrap_err();
            assert!(
                matches!(err, AppError::InvalidInput(_)),
                "expected InvalidInput for '{invalid}', got {err:?}"
            );
        }
    }
}
