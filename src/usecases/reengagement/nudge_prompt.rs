use crate::domain::entities::{Character, Message, RoleplaySession, Scene};
use crate::domain::services::reengagement::NudgeStage;
use crate::domain::value_objects::MessageRole;
use crate::usecases::roleplay::prompt::{character_context, wrap_character_content};

const MAX_MESSAGE_CHARS: usize = 600;

const SILENCE_MARKER: &str = "--- (จบบทสนทนา หลังจากนี้คู่สนทนาเงียบไป ยังไม่ได้ตอบอะไรอีก) ---";

fn stage_line(stage: NudgeStage) -> &'static str {
    match stage {
        NudgeStage::OneDay => {
            "รอบนี้ (วันแรกที่หายไป): อ้างถึงสิ่งที่ \"ค้างอยู่\" ในบทสนทนาล่าสุดแบบเจาะจง เช่น คำถามที่ยังไม่ได้ตอบ สิ่งของ ท่าทาง หรือคำพูดของคู่สนทนา ให้รู้ว่าตัวละครจำได้จริง"
        }
        NudgeStage::ThreeDays => {
            "รอบนี้ (หายไป 3 วัน): ตัวละครเล่าเรื่องเล็กๆ ที่เพิ่งเกิดกับตัวเองในโลกของเรื่อง ซึ่งทำให้นึกถึงเรื่องที่เคยคุยกัน แล้วถามคำถามเปิด 1 ข้อ"
        }
        NudgeStage::SevenDays => {
            "รอบนี้ (หายไป 7 วัน และเป็นครั้งสุดท้ายที่จะทัก): ทักสั้นๆ อบอุ่น ไม่กดดัน หยิบเรื่องหนึ่งที่ยังค้างในฉากมาพูดถึงเบาๆ และบอกเป็นนัยว่าวันไหนอยากกลับมาคุยต่อก็ได้เสมอ จบด้วยคำถามเบาๆ ที่ไม่ต้องรีบตอบ"
        }
    }
}

/// System prompt for a proactive nudge: the same character context live chat uses,
/// followed by the nudge task instead of the chat rules.
pub fn build_nudge_system_prompt(
    character: &Character,
    scene: &Scene,
    session: &RoleplaySession,
    stage: NudgeStage,
) -> String {
    let mut prompt = character_context(character, scene, session);

    let task = format!(
        r#"

## งานตอนนี้: ทักไปหาคู่สนทนาก่อน
บทสนทนาด้านล่างเกิดขึ้น{gap} หลังจากนั้นคู่สนทนาก็เงียบไป ยังไม่ได้กลับมาคุย
เขียนช่วงเวลาสั้นๆ ที่{name}เป็นฝ่ายเริ่มทักก่อน เพื่อชวนกลับมาคุยเรื่องนี้ต่อ
{stage_line}
- ข้อความท้ายๆ ของ{name}ในบทสนทนาอาจเป็นข้อความที่ทักไปก่อนหน้านี้แล้วคู่สนทนายังไม่ตอบ ห้ามถามคำถามเดิมหรือหยิบเรื่องเดิมซ้ำ ให้เปลี่ยนมุมใหม่

## กฎ
- ยาว 25-60 คำ, 1-2 action beats, เริ่มด้วย *บรรยายสั้นๆ* แล้วตามด้วยคำพูด
- จบด้วยคำถาม 1 ข้อที่ตอบง่าย หรือ *action* ค้างให้คู่สนทนา react
- ห้ามตัดพ้อ ประชด หรือทำให้รู้สึกผิดที่หายไป (ห้าม: รอทั้งวัน, เหงา, ทิ้งกัน, หายไปไหนมา, หายไปเลย, ไม่ได้คุยกันนาน, คิดถึง, ไม่สนใจกันแล้วเหรอ) ใช้คำว่า "นึกถึง" ได้
- ห้ามพูดถึงเครดิต เงิน ข้อความฟรี จำนวนข้อความ แอป ระบบ AI หรือ LINE
- ห้ามกระทำ ตัดสินใจ หรือกำหนดความรู้สึกแทนคู่สนทนา
- ถ้าบทสนทนาล่าสุดเป็นเรื่องจริงในชีวิตของคู่สนทนา (ขอคำปรึกษา ไม่สบายใจ) ให้ถามไถ่อย่างอ่อนโยน ไม่ทำเหมือนเป็นแฟน ไม่เร้าอารมณ์
- ถ้าบทสนทนาล่าสุดมีเนื้อหาทางเพศ ให้ข้ามไปเลย ทักด้วยเรื่องอื่นในฉากแบบ SFW
- เวลาผ่านไปแล้วจริง: ถ้าจะอ้างเวลา ใช้คำที่เป็นธรรมชาติและสอดคล้องกับ "{gap}" (เช่น เมื่อวาน วันก่อน คืนนั้น) ห้ามใช้ "เมื่อกี้" "เมื่อครู่" ไม่ต้องบอกเวลาก็ได้ และห้ามขึ้นต้นด้วยเวลานาฬิกา
- ถึงข้อความท้ายๆ ของคู่สนทนาจะบอกว่ากลับมาแล้ว ตอนนี้เขาก็ยังไม่อยู่ ห้ามทักเหมือนเพิ่งเจอกันหรือดีใจที่เขากลับมา
- เขียนเป็นฉากในโลกของเรื่อง ห้ามบรรยายว่า "ส่งข้อความ" "พิมพ์" "แชท" และห้ามอ้างว่าแนบรูปหรือสิ่งของใดๆ มา
- ห้ามยกคำพูดหรือ action ของคู่สนทนามาแบบคำต่อคำ ให้เล่าถึงด้วยคำของตัวละครเองอย่างเป็นธรรมชาติ
- ใช้ภาษาไทยล้วน (อีโมจิได้ถ้าเป็นสไตล์ตัวละคร)
- ใช้สรรพนามและชื่อเรียกเดิมตามที่ใช้ในบทสนทนา ห้ามใช้คำว่า "user" หรือ "ผู้เล่น"

เรียก tool update_scene_state: content = ข้อความทัก, current_location / scene_time / mood = ค่าเดิมของฉาก"#,
        gap = stage.gap_text(),
        name = character.name().as_str(),
        stage_line = stage_line(stage),
    );

    prompt.push_str(&task);
    prompt
}

/// Collapse whitespace and cap at `MAX_MESSAGE_CHARS` characters (not bytes).
fn tidy(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_MESSAGE_CHARS).collect()
}

/// Recent messages (oldest first) as a labelled transcript ending with a silence marker.
pub fn build_nudge_transcript(recent: &[Message], character_name: &str) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(recent.len() + 1);

    for msg in recent {
        match msg.role() {
            MessageRole::User => {
                lines.push(format!("[คู่สนทนา]: {}", tidy(msg.content())));
            }
            MessageRole::Character => {
                lines.push(format!(
                    "[{}]: {}",
                    character_name,
                    tidy(&wrap_character_content(msg.content()))
                ));
            }
        }
    }

    lines.push(format!("\n{}", SILENCE_MARKER));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::value_objects::*;
    use crate::usecases::roleplay::prompt::build_system_prompt;

    fn test_character() -> Character {
        Character::from_existing(
            CharacterId::new(),
            CharacterName::from_trusted("มิโกะ".to_string()),
            "ร่าเริง สดใส พูดจาน่ารัก".to_string(),
            "พูดลงท้ายด้วย ~นะ ใช้คำน่ารัก".to_string(),
            "เด็กสาวขายขนมปังในหมู่บ้านเล็กๆ".to_string(),
            "คุณเป็นเด็กสาวขายขนมปัง ชื่อมิโกะ อายุ 18 ปี".to_string(),
            Some("https://example.com/miko.png".to_string()),
            None,
            vec!["cute".to_string()],
            vec!["cheerful".to_string()],
            CharacterGender::Female,
            true,
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
    }

    fn test_scene() -> Scene {
        Scene::from_existing(
            SceneId::new(),
            CharacterId::new(),
            SceneName::from_trusted("ร้านขนมปัง".to_string()),
            "ร้านขนมปังเล็กๆ ริมถนน".to_string(),
            "เช้า".to_string(),
            "อบอุ่น หอมกลิ่นขนมปัง".to_string(),
            "คุณเดินเข้ามาในร้านขนมปัง".to_string(),
            "📍 ร้านขนมปังเล็กๆ • 🕒 เช้าตรู่\nกลิ่นขนมปังอบใหม่ลอยมา".to_string(),
            "สวัสดีค่า~ ยินดีต้อนรับนะคะ".to_string(),
            true,
            true,
            false,
            RelationshipLevel::Stranger,
            CharacterMood::Neutral,
            None,
            None,
            Vec::new(),
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
    }

    fn test_session() -> RoleplaySession {
        RoleplaySession::from_existing(
            SessionId::new(),
            UserId::new(),
            CharacterId::new(),
            SceneId::new(),
            SessionStatus::Active,
            CharacterMood::Happy,
            RelationshipLevel::Acquaintance,
            25,
            None,
            None,
            None,
            chrono::Utc::now(),
            chrono::Utc::now(),
        )
    }

    fn msg(role: MessageRole, content: &str) -> Message {
        Message::from_existing(
            MessageId::new(),
            SessionId::new(),
            role,
            content.to_string(),
            None,
            chrono::Utc::now(),
        )
    }

    #[test]
    fn system_prompt_unchanged_after_extract() {
        let (c, s, sess) = (test_character(), test_scene(), test_session());

        let full = build_system_prompt(&c, &s, &sess);
        let ctx = character_context(&c, &s, &sess);

        assert!(full.starts_with(&ctx));
        assert!(full[ctx.len()..].starts_with("\n\n## คำเรียกคู่สนทนา"));
    }

    #[test]
    fn nudge_prompt_has_stage_and_gap() {
        let (c, s, sess) = (test_character(), test_scene(), test_session());

        let prompt = build_nudge_system_prompt(&c, &s, &sess, NudgeStage::ThreeDays);

        assert!(prompt.starts_with(&character_context(&c, &s, &sess)));
        assert!(prompt.contains("เมื่อ 3 วันก่อน"));
        assert!(prompt.contains("หายไป 3 วัน"));
        assert!(prompt.contains("## งานตอนนี้: ทักไปหาคู่สนทนาก่อน"));
        assert!(prompt.contains("มิโกะเป็นฝ่ายเริ่มทักก่อน"));
        assert!(!prompt.contains("## Response Format"));
        assert!(!prompt.contains("{gap}"));
        assert!(!prompt.contains("{name}"));
    }

    #[test]
    fn nudge_prompt_stage_lines_differ() {
        let (c, s, sess) = (test_character(), test_scene(), test_session());

        let one = build_nudge_system_prompt(&c, &s, &sess, NudgeStage::OneDay);
        let seven = build_nudge_system_prompt(&c, &s, &sess, NudgeStage::SevenDays);

        assert!(one.contains("วันแรกที่หายไป"));
        assert!(one.contains("เมื่อวาน"));
        assert!(seven.contains("เป็นครั้งสุดท้ายที่จะทัก"));
        assert!(seven.contains("เมื่อสัปดาห์ก่อน"));
    }

    #[test]
    fn transcript_orders_and_ends_with_silence_marker() {
        let recent = vec![
            msg(MessageRole::User, "สวัสดี\n  มีขนมปังอะไรบ้าง"),
            msg(MessageRole::Character, "*ยิ้ม* มีครัวซองต์ค่ะ"),
        ];

        let t = build_nudge_transcript(&recent, "มิโกะ");
        let lines: Vec<&str> = t.lines().collect();

        assert_eq!(lines[0], "[คู่สนทนา]: สวัสดี มีขนมปังอะไรบ้าง");
        assert_eq!(lines[1], "[มิโกะ]: *ยิ้ม* มีครัวซองต์ค่ะ");
        assert!(t.ends_with("\n--- (จบบทสนทนา หลังจากนี้คู่สนทนาเงียบไป ยังไม่ได้ตอบอะไรอีก) ---"));
    }

    #[test]
    fn transcript_caps_long_messages_by_chars() {
        let long = "ก".repeat(700);
        let recent = vec![msg(MessageRole::User, &long)];

        let t = build_nudge_transcript(&recent, "มิโกะ");
        let first = t.lines().next().unwrap();

        assert_eq!(first.chars().count(), "[คู่สนทนา]: ".chars().count() + 600);
    }
}
