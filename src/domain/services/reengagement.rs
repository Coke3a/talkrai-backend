use chrono::{DateTime, Datelike, Duration, Timelike, Utc};

/// How long a user has been away when a nudge fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NudgeStage {
    OneDay,
    ThreeDays,
    SevenDays,
}

impl NudgeStage {
    pub fn from_days_since(days: i64) -> Option<NudgeStage> {
        match days {
            1 => Some(NudgeStage::OneDay),
            3 => Some(NudgeStage::ThreeDays),
            7 => Some(NudgeStage::SevenDays),
            _ => None,
        }
    }

    pub fn as_i16(&self) -> i16 {
        match self {
            NudgeStage::OneDay => 1,
            NudgeStage::ThreeDays => 3,
            NudgeStage::SevenDays => 7,
        }
    }

    pub fn gap_text(&self) -> &'static str {
        match self {
            NudgeStage::OneDay => "เมื่อวาน",
            NudgeStage::ThreeDays => "เมื่อ 3 วันก่อน",
            NudgeStage::SevenDays => "เมื่อสัปดาห์ก่อน",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NudgeRejection {
    NoLeadingNarration,
    Length(usize),
    Banned(&'static str),
    ForeignScript,
    /// A Thai mark stacked on itself or two tone marks in a row (model output glitch).
    GarbledThai,
}

const MIN_LEN: usize = 60;
const MAX_LEN: usize = 400;

/// Guilt-trip, product-speak and meta words a generated nudge must never contain.
/// Matching is case-sensitive plain substring.
const BANNED: [&str; 22] = [
    "เครดิต",
    "ข้อความ",
    "ฟรี",
    "แอป",
    "AI",
    "LINE",
    "ไลน์",
    "รอทั้งวัน",
    "ทิ้งกัน",
    "หายไปไหน",
    "หายไปเลย",
    "เหงา",
    "ไม่ได้คุยกันนาน",
    "คิดถึง",
    "user",
    "ผู้เล่น",
    "เมื่อกี้",
    "เมื่อครู่",
    "แนบรูป",
    "ยินดีต้อนรับ",
    "สองทุ่ม",
    "20:00",
];

/// Validates a model-written nudge and returns the normalized text
/// (trimmed, Arabic question mark `؟` replaced with `?`).
pub fn validate_nudge(raw: &str) -> Result<String, NudgeRejection> {
    let text = raw.replace('\u{061F}', "?").trim().to_string();

    for &word in BANNED.iter() {
        if text.contains(word) {
            return Err(NudgeRejection::Banned(word));
        }
    }
    if text.contains("ดีใจ") && text.contains("กลับมา") {
        return Err(NudgeRejection::Banned("ดีใจ…กลับมา"));
    }

    let foreign = text
        .chars()
        .any(|c| ('\u{0600}'..='\u{06FF}').contains(&c) || ('\u{4E00}'..='\u{9FFF}').contains(&c));
    if foreign {
        return Err(NudgeRejection::ForeignScript);
    }

    if has_garbled_thai(&text) {
        return Err(NudgeRejection::GarbledThai);
    }

    if !text.starts_with('*') {
        return Err(NudgeRejection::NoLeadingNarration);
    }

    let len = text.chars().count();
    if !(MIN_LEN..=MAX_LEN).contains(&len) {
        return Err(NudgeRejection::Length(len));
    }

    Ok(text)
}

fn is_thai_combining_mark(c: char) -> bool {
    c == '\u{0E31}'
        || ('\u{0E34}'..='\u{0E3A}').contains(&c)
        || ('\u{0E47}'..='\u{0E4E}').contains(&c)
}

fn is_thai_tone_mark(c: char) -> bool {
    ('\u{0E48}'..='\u{0E4B}').contains(&c)
}

/// Seen in model output as "นั้่่ง" / "ยัังไม่": the same mark twice, or two tone marks, in a row.
fn has_garbled_thai(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars.windows(2).any(|w| {
        (is_thai_combining_mark(w[0]) && w[0] == w[1])
            || (is_thai_tone_mark(w[0]) && is_thai_tone_mark(w[1]))
    })
}

/// Bonus credits to offer with a nudge, or 0 when the user is not eligible.
pub fn gift_offer(
    available: i32,
    last_granted_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    below: i32,
    bonus: i32,
    cooldown_days: i64,
) -> i32 {
    if available >= below {
        return 0;
    }
    if let Some(last) = last_granted_at {
        if now - last < Duration::days(cooldown_days) {
            return 0;
        }
    }
    bonus
}

/// Turns the user can play after claiming: the +2 is the minimum check-in credit.
pub fn turns_after_claim(available: i32, bonus: i32) -> i32 {
    (available.max(0) + bonus + 2) / 2
}

const WEEKDAYS: [&str; 7] = ["จ.", "อ.", "พ.", "พฤ.", "ศ.", "ส.", "อา."];
const MONTHS: [&str; 12] = [
    "ม.ค.",
    "ก.พ.",
    "มี.ค.",
    "เม.ย.",
    "พ.ค.",
    "มิ.ย.",
    "ก.ค.",
    "ส.ค.",
    "ก.ย.",
    "ต.ค.",
    "พ.ย.",
    "ธ.ค.",
];

/// Deadline as shown to the user, in Bangkok time (UTC+7), e.g. "ส. 5 ธ.ค. 20:00".
pub fn thai_deadline_label(at: DateTime<Utc>) -> String {
    let local = at + Duration::hours(7);
    format!(
        "{} {} {} {:02}:{:02}",
        WEEKDAYS[local.weekday().num_days_from_monday() as usize],
        local.day(),
        MONTHS[local.month0() as usize],
        local.hour(),
        local.minute(),
    )
}

/// Static nudge used when the model output is missing or rejected.
pub fn fallback_nudge(stage: NudgeStage, name: &str) -> String {
    match stage {
        NudgeStage::OneDay => {
            format!("*{name}เงยหน้าขึ้น รอยยิ้มบางๆ ปรากฏที่มุมปาก*\nเรื่องเมื่อวานยังค้างอยู่ตรงนี้นะ อยากคุยต่อไหม?")
        }
        NudgeStage::ThreeDays => {
            format!("*{name}นึกถึงเรื่องที่เราคุยกันค้างไว้*\nช่วงนี้เป็นยังไงบ้าง ว่างเมื่อไหร่มาคุยต่อกันนะ")
        }
        NudgeStage::SevenDays => {
            format!("*{name}ยิ้มบางๆ แล้วเงยหน้าขึ้นมอง*\nวันไหนอยากกลับมาคุยต่อ ก็มาได้เสมอนะ ไม่ต้องรีบเลย")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn stage_from_days() {
        assert_eq!(NudgeStage::from_days_since(0), None);
        assert_eq!(NudgeStage::from_days_since(1), Some(NudgeStage::OneDay));
        assert_eq!(NudgeStage::from_days_since(2), None);
        assert_eq!(NudgeStage::from_days_since(3), Some(NudgeStage::ThreeDays));
        assert_eq!(NudgeStage::from_days_since(7), Some(NudgeStage::SevenDays));
        assert_eq!(NudgeStage::from_days_since(8), None);
    }

    #[test]
    fn stage_values_and_gap_text() {
        assert_eq!(NudgeStage::OneDay.as_i16(), 1);
        assert_eq!(NudgeStage::ThreeDays.as_i16(), 3);
        assert_eq!(NudgeStage::SevenDays.as_i16(), 7);
        assert_eq!(NudgeStage::OneDay.gap_text(), "เมื่อวาน");
        assert_eq!(NudgeStage::ThreeDays.gap_text(), "เมื่อ 3 วันก่อน");
        assert_eq!(NudgeStage::SevenDays.gap_text(), "เมื่อสัปดาห์ก่อน");
    }

    #[test]
    fn validate_nudge_accepts_poc_sample() {
        let raw = "*ลุคหมุนแก้วเปล่าช้าๆ ใต้แสงสีทอง ก่อนยิ้มมุมปาก* เมื่อวานเราทิ้งคำถามไว้ตรงหน้าเคาน์เตอร์ จะเริ่มจากเครื่องดื่มสักแก้ว หรือนั่งพักเงียบๆ ก่อนดีครับ؟";
        let out = validate_nudge(raw).unwrap();
        assert!(out.ends_with('?'));
    }

    #[test]
    fn validate_nudge_rejects_guilt() {
        assert_eq!(validate_nudge("คิดถึง"), Err(NudgeRejection::Banned("คิดถึง")));
    }

    #[test]
    fn validate_nudge_rejects_welcome_back() {
        let raw = "*ลุควางแก้วลงเบาๆ แล้วหันมามอง* ดีใจมากเลยที่เธอกลับมา วันนี้อยากเล่าเรื่องไหนต่อดี";
        assert_eq!(
            validate_nudge(raw),
            Err(NudgeRejection::Banned("ดีใจ…กลับมา"))
        );
    }

    #[test]
    fn validate_nudge_rejects_no_narration() {
        let raw = "ก".repeat(80);
        assert_eq!(
            validate_nudge(&raw),
            Err(NudgeRejection::NoLeadingNarration)
        );
    }

    #[test]
    fn validate_nudge_rejects_short() {
        let short = format!("*{}", "ก".repeat(58));
        assert_eq!(short.chars().count(), 59);
        assert_eq!(validate_nudge(&short), Err(NudgeRejection::Length(59)));

        let ok = format!("*{}", "ก".repeat(59));
        assert!(validate_nudge(&ok).is_ok());
    }

    #[test]
    fn validate_nudge_rejects_cjk() {
        let raw = format!("*{}中", "ก".repeat(70));
        assert_eq!(validate_nudge(&raw), Err(NudgeRejection::ForeignScript));
    }

    #[test]
    fn validate_nudge_rejects_product_talk() {
        let raw = "*ทะเลนั่งจิ้มน้ำด้วยเท้า* คุณเคยบอกว่าจะกลับมาช่วงฟรีวันละ 25 ครั้ง วันนี้มีเวลาว่างไหมคะ? ช่วยเลือกให้หน่อยนะ";
        assert_eq!(validate_nudge(raw), Err(NudgeRejection::Banned("ฟรี")));

        let raw = "*ทะเลยิ้มเบาๆ* สัปดาห์ก่อนคุณบอกว่า 25 ข้อความต่อวันมันหนักเกินไปใช่ไหม วันนี้อยู่สบายดีไหมคะ?";
        assert_eq!(validate_nudge(raw), Err(NudgeRejection::Banned("ข้อความ")));
    }

    #[test]
    fn validate_nudge_rejects_disappeared() {
        let raw = "*ไคร์เงยหน้าจากกองเอกสาร* เมื่อวานถามผมเรื่องแบบฝึกหัด แล้วหายไปเลยนะ เธอทำเสร็จแล้วเหรอ หรือติดตรงไหนอยู่?";
        assert_eq!(validate_nudge(raw), Err(NudgeRejection::Banned("หายไปเลย")));
    }

    #[test]
    fn validate_nudge_rejects_garbled_thai() {
        let stacked_tones =
            "*พีทหยุดอยู่หน้าประตูครัว* เฮียนึกถึงกลิ่นข้าวต้มปลากุ่่งนั้่่งอยู่เลยนะ วันไหนว่างก็มาคุยกันต่อนะครับ 555";
        assert_eq!(
            validate_nudge(stacked_tones),
            Err(NudgeRejection::GarbledThai)
        );

        let doubled_vowel =
            "*ธามวางแก้วลงบนเคาน์เตอร์เบาๆ* คืนนั้น... เพลงยัังไม่จบเลยนะ ถ้าวันไหนอยากฟังเพลงช้าต่อก็มาได้นะครับ";
        assert_eq!(
            validate_nudge(doubled_vowel),
            Err(NudgeRejection::GarbledThai)
        );
    }

    #[test]
    fn validate_nudge_allows_vowel_plus_tone() {
        // ที่ / นี้ / เรื่อง: an upper vowel followed by one tone mark is normal Thai.
        let raw = "*ลุควางแก้วลงเบาๆ* เรื่องที่คุยกันคืนนั้นยังอยู่ในหัวผมนะครับ คืนนี้อยากเริ่มจากเครื่องดื่มแก้วไหนดีครับ?";
        assert!(validate_nudge(raw).is_ok());
    }

    #[test]
    fn gift_offer_rules() {
        let now = at("2026-12-03T13:00:00Z");
        assert_eq!(gift_offer(3, None, now, 4, 8, 7), 8);
        assert_eq!(gift_offer(4, None, now, 4, 8, 7), 0);
        assert_eq!(
            gift_offer(3, Some(now - Duration::days(6)), now, 4, 8, 7),
            0
        );
        assert_eq!(
            gift_offer(3, Some(now - Duration::days(7)), now, 4, 8, 7),
            8
        );
    }

    #[test]
    fn turns_after_claim_examples() {
        assert_eq!(turns_after_claim(0, 8), 5);
        assert_eq!(turns_after_claim(3, 8), 6);
    }

    #[test]
    fn deadline_label() {
        let sent = at("2026-12-03T13:00:00Z");
        assert_eq!(
            thai_deadline_label(sent + Duration::hours(48)),
            "ส. 5 ธ.ค. 20:00"
        );
    }

    #[test]
    fn fallback_passes_validation() {
        for stage in [
            NudgeStage::OneDay,
            NudgeStage::ThreeDays,
            NudgeStage::SevenDays,
        ] {
            let text = fallback_nudge(stage, "ลุค");
            assert_eq!(validate_nudge(&text), Ok(text.clone()), "{stage:?}");
        }
    }
}
