use std::path::Path;
use windows::{
    core::HSTRING,
    Globalization::Language,
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
        ExifOrientationMode, SoftwareBitmap,
    },
    Media::Ocr::OcrEngine,
    Storage::StorageFile,
};

pub fn available_languages() -> Vec<String> {
    let Ok(_apartment) = crate::winrt_runtime::Apartment::current() else {
        return Vec::new();
    };
    available_languages_in_apartment()
}

fn available_languages_in_apartment() -> Vec<String> {
    let Ok(languages) = OcrEngine::AvailableRecognizerLanguages() else {
        return Vec::new();
    };
    let Ok(count) = languages.Size() else {
        return Vec::new();
    };
    (0..count)
        .filter_map(|index| languages.GetAt(index).ok())
        .filter_map(|language| language.LanguageTag().ok())
        .map(|tag| tag.to_string())
        .collect()
}

fn user_profile_language_tag() -> Option<String> {
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().ok()?;
    let language = engine.RecognizerLanguage().ok()?;
    language.LanguageTag().ok().map(|tag| tag.to_string())
}

const NO_TEXT: &str = "没有识别到文字。请换一张清晰图片，或切换原文识别语言。";

/// One recognized word and its box `[x, y, width, height]` in original image pixels.
#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    pub rect: [f32; 4],
}

/// OCR lines together with the Windows OCR language tag that produced them.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct Recognized {
    pub lines: Vec<Vec<Word>>,
    pub language: Option<String>,
}

/// Recognized lines, each a list of words with their positions.
#[allow(dead_code)]
pub fn recognize_lines(path: &Path, language_tag: &str) -> Result<Vec<Vec<Word>>, String> {
    recognize_lines_with_hints(path, language_tag, &[], false).map(|result| result.lines)
}

/// Runs Windows OCR against `path`, decoding the image once and selecting the best match across
/// candidate OCR language packs.
///
/// - When `language_tag == "auto"`, evaluates installed OCR language packs (prioritizing
///   `hint_languages` and the Windows profile language, covering distinct installed scripts) and
///   picks the best recognition result.
/// - When `language_tag` names a specific pack and `auto_expand_hints` is true (two-way mode),
///   evaluates both the chosen pack and installed packs matching `hint_languages` so switching
///   between the two languages works automatically on screenshots too.
/// - When `language_tag` names a specific pack and `auto_expand_hints` is false, runs that pack
///   first and only falls back to other installed packs if it finds no text at all.
#[allow(dead_code)]
pub fn recognize_lines_with_hints(
    path: &Path,
    language_tag: &str,
    hint_languages: &[&str],
    auto_expand_hints: bool,
) -> Result<Recognized, String> {
    // Keep this guard outside WinRT calls: OcrResult and its line/word interfaces are read here.
    // Only owned Strings/rectangles leave the apartment, never WinRT interface pointers.
    let _apartment = crate::winrt_runtime::Apartment::current()?;
    let installed = available_languages_in_apartment();
    let user_profile = user_profile_language_tag();

    let (primary, fallback) = plan_candidates(
        language_tag,
        hint_languages,
        auto_expand_hints,
        &installed,
        user_profile.as_deref(),
    );

    if primary.is_empty() && fallback.is_empty() {
        return Err(
            "未检测到可用的 Windows OCR 语言包，请在 Windows 设置 → 时间和语言 中添加语言包。"
                .into(),
        );
    }

    let (bitmap, scale) = decode_bitmap(path)?;
    let mut tried = Vec::new();
    let mut first_engine_error: Option<String> = None;

    let mut run_batch = |tags: &[String]| -> Result<Option<Recognized>, String> {
        let mut results = Vec::new();
        for tag in tags {
            match create_engine(tag) {
                Ok((engine, actual_tag)) => {
                    if !tried.iter().any(|existing: &String| existing.eq_ignore_ascii_case(&actual_tag)) {
                        tried.push(actual_tag.clone());
                    }
                    let lines = recognize_with_engine(&engine, &bitmap, scale)?;
                    if !lines.is_empty() {
                        results.push((actual_tag, lines));
                    }
                }
                Err(error) => {
                    if first_engine_error.is_none() {
                        first_engine_error = Some(error);
                    }
                }
            }
        }
        Ok(pick_best_candidate(results))
    };

    if let Some(best) = run_batch(&primary)? {
        return Ok(best);
    }
    if !fallback.is_empty() {
        if let Some(best) = run_batch(&fallback)? {
            return Ok(best);
        }
    }

    if !tried.is_empty() {
        Err(format!(
            "没有识别到文字（已尝试：{}）。请换一张清晰图片，或在 Windows 设置中安装对应语言的 OCR 语言包。",
            tried.join("、")
        ))
    } else {
        Err(first_engine_error.unwrap_or_else(|| NO_TEXT.into()))
    }
}

/// Returns whether any installed Windows OCR language pack matches a hint such as `"zh-Hans"` or `"en"`.
#[allow(dead_code)]
pub fn has_installed_language_for_hint(hint: &str, installed: &[String]) -> bool {
    match_installed_tag(hint, installed).is_some()
}

fn create_engine(language_tag: &str) -> Result<(OcrEngine, String), String> {
    let engine = if language_tag == "auto" {
        OcrEngine::TryCreateFromUserProfileLanguages()
    } else {
        let language = Language::CreateLanguage(&HSTRING::from(language_tag))
            .map_err(|error| format!("OCR 语言无效：{error}"))?;
        OcrEngine::TryCreateFromLanguage(&language)
    }
    .map_err(|error| format!("无法创建 Windows OCR：{error}"))?;
    let actual_tag = engine
        .RecognizerLanguage()
        .ok()
        .and_then(|language| language.LanguageTag().ok())
        .map(|tag| tag.to_string())
        .unwrap_or_else(|| language_tag.to_owned());
    Ok((engine, actual_tag))
}

/// Decodes and scales `path` once into a Bgra8 `SoftwareBitmap` within Windows OCR limits.
fn decode_bitmap(path: &Path) -> Result<(SoftwareBitmap, f32), String> {
    let file_path = path.to_str().ok_or("图片路径无法转换为 Unicode。")?;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(file_path))
        .and_then(|operation| operation.get())
        .map_err(|error| format!("Windows 无法打开图片：{error}"))?;
    let stream = file
        .OpenReadAsync()
        .and_then(|operation| operation.get())
        .map_err(|error| format!("读取图片失败：{error}"))?;
    let decoder = BitmapDecoder::CreateAsync(&stream)
        .and_then(|operation| operation.get())
        .map_err(|error| format!("Windows 无法解码图片：{error}"))?;

    let width = decoder.PixelWidth().map_err(|error| error.to_string())?;
    let height = decoder.PixelHeight().map_err(|error| error.to_string())?;
    let max = OcrEngine::MaxImageDimension().map_err(|error| error.to_string())?;
    let scale = (max as f64 / width.max(height) as f64).min(1.0);
    let bitmap = if scale < 1.0 {
        let transform = BitmapTransform::new().map_err(|error| error.to_string())?;
        transform
            .SetScaledWidth(((width as f64 * scale).round() as u32).max(1))
            .map_err(|error| error.to_string())?;
        transform
            .SetScaledHeight(((height as f64 * scale).round() as u32).max(1))
            .map_err(|error| error.to_string())?;
        decoder.GetSoftwareBitmapTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
            &transform,
            ExifOrientationMode::RespectExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
    } else {
        decoder.GetSoftwareBitmapConvertedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
        )
    }
    .and_then(|operation| operation.get())
    .map_err(|error| format!("准备 OCR 图片失败：{error}"))?;
    Ok((bitmap, scale as f32))
}

fn recognize_with_engine(
    engine: &OcrEngine,
    bitmap: &SoftwareBitmap,
    scale: f32,
) -> Result<Vec<Vec<Word>>, String> {
    let result = engine
        .RecognizeAsync(bitmap)
        .and_then(|operation| operation.get())
        .map_err(|error| format!("Windows OCR 识别失败：{error}"))?;
    let read = |error: windows::core::Error| format!("读取 OCR 结果失败：{error}");
    let mut lines = Vec::new();
    for line in result.Lines().map_err(read)? {
        let mut words = Vec::new();
        for word in line.Words().map_err(read)? {
            let rect = word.BoundingRect().map_err(read)?;
            words.push(Word {
                text: word.Text().map_err(read)?.to_string(),
                // OCR ran on a downscaled bitmap when the image was too large.
                rect: [rect.X, rect.Y, rect.Width, rect.Height].map(|value| value / scale),
            });
        }
        if !words.is_empty() {
            lines.push(words);
        }
    }
    Ok(lines)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OcrScript {
    Han,
    Kana,
    Hangul,
    Cyrillic,
    Latin,
    Other,
}

fn primary_subtag(tag: &str) -> String {
    tag.trim()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn tag_script(tag: &str) -> OcrScript {
    match primary_subtag(tag).as_str() {
        "zh" => OcrScript::Han,
        "ja" => OcrScript::Kana,
        "ko" => OcrScript::Hangul,
        "ru" | "uk" | "bg" | "sr" | "be" | "mk" => OcrScript::Cyrillic,
        "en" | "fr" | "de" | "es" | "pt" | "it" | "nl" | "pl" | "sv" | "no" | "nb" | "nn"
        | "da" | "fi" | "cs" | "ro" | "hu" | "tr" | "vi" | "id" | "ms" | "ca" | "hr" | "sk"
        | "sl" => OcrScript::Latin,
        _ => OcrScript::Other,
    }
}

fn is_traditional_zh(tag: &str) -> bool {
    tag.split(['-', '_']).skip(1).any(|part| {
        part.eq_ignore_ascii_case("hant")
            || part.eq_ignore_ascii_case("tw")
            || part.eq_ignore_ascii_case("hk")
            || part.eq_ignore_ascii_case("mo")
    })
}

fn is_simplified_zh(tag: &str) -> bool {
    tag.split(['-', '_']).skip(1).any(|part| {
        part.eq_ignore_ascii_case("hans")
            || part.eq_ignore_ascii_case("cn")
            || part.eq_ignore_ascii_case("sg")
    })
}

fn match_installed_tag(hint: &str, installed: &[String]) -> Option<String> {
    let trimmed = hint.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = installed
        .iter()
        .find(|tag| tag.eq_ignore_ascii_case(trimmed))
    {
        return Some(exact.clone());
    }
    let primary = primary_subtag(trimmed);
    if primary == "zh" {
        if is_traditional_zh(trimmed) {
            if let Some(found) = installed
                .iter()
                .find(|tag| primary_subtag(tag) == "zh" && is_traditional_zh(tag))
            {
                return Some(found.clone());
            }
        } else if is_simplified_zh(trimmed) {
            if let Some(found) = installed
                .iter()
                .find(|tag| primary_subtag(tag) == "zh" && is_simplified_zh(tag))
            {
                return Some(found.clone());
            }
        }
    }
    installed
        .iter()
        .find(|tag| primary_subtag(tag) == primary)
        .cloned()
}

fn push_unique(list: &mut Vec<String>, candidate: String) {
    if !list
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&candidate))
    {
        list.push(candidate);
    }
}

fn script_represented(list: &[String], candidate: &str) -> bool {
    let script = tag_script(candidate);
    if script == OcrScript::Other {
        let primary = primary_subtag(candidate);
        list.iter().any(|existing| primary_subtag(existing) == primary)
    } else {
        list.iter().any(|existing| tag_script(existing) == script)
    }
}

/// Splits candidate OCR tags into `(primary, fallback)`.
/// All `primary` tags are evaluated and compared; `fallback` runs only if `primary` yields no text.
fn plan_candidates(
    language_tag: &str,
    hint_languages: &[&str],
    auto_expand_hints: bool,
    installed: &[String],
    user_profile: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let mut primary = Vec::new();
    let mut fallback = Vec::new();

    if language_tag == "auto" {
        for hint in hint_languages {
            if let Some(tag) = match_installed_tag(hint, installed) {
                push_unique(&mut primary, tag);
            }
        }
        if let Some(profile) = user_profile {
            if !script_represented(&primary, profile) {
                push_unique(&mut primary, profile.to_owned());
            }
        }
        for tag in installed {
            if !script_represented(&primary, tag) {
                push_unique(&mut primary, tag.clone());
            }
        }
        if primary.is_empty() && !installed.is_empty() {
            primary.push(installed[0].clone());
        } else if primary.is_empty() {
            primary.push("auto".into());
        }
        return (primary, fallback);
    }

    let chosen = installed
        .iter()
        .find(|tag| tag.eq_ignore_ascii_case(language_tag))
        .cloned()
        .unwrap_or_else(|| language_tag.to_owned());
    push_unique(&mut primary, chosen);

    if auto_expand_hints {
        for hint in hint_languages {
            if let Some(tag) = match_installed_tag(hint, installed) {
                if !script_represented(&primary, &tag)
                    || (primary_subtag(&tag) == "zh"
                        && !primary
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(&tag)))
                {
                    push_unique(&mut primary, tag);
                }
            }
        }
    }

    // Fallback runs only when `primary` returns zero recognized text.
    let already_covered = |tag: &str, primary: &[String], fallback: &[String]| {
        primary
            .iter()
            .chain(fallback.iter())
            .any(|existing| existing.eq_ignore_ascii_case(tag))
    };
    let script_covered = |tag: &str, primary: &[String], fallback: &[String]| {
        let combined: Vec<String> = primary.iter().chain(fallback.iter()).cloned().collect();
        script_represented(&combined, tag)
    };
    for hint in hint_languages {
        if let Some(tag) = match_installed_tag(hint, installed) {
            if !already_covered(&tag, &primary, &fallback) {
                fallback.push(tag);
            }
        }
    }
    if let Some(profile) = user_profile {
        if !already_covered(profile, &primary, &fallback)
            && !script_covered(profile, &primary, &fallback)
        {
            fallback.push(profile.to_owned());
        }
    }
    for tag in installed {
        if !already_covered(tag, &primary, &fallback) && !script_covered(tag, &primary, &fallback) {
            fallback.push(tag.clone());
        }
    }

    (primary, fallback)
}

#[derive(Default)]
struct TextStats {
    han: usize,
    kana: usize,
    hangul: usize,
    cyrillic: usize,
    latin: usize,
    other_alpha: usize,
    digits: usize,
    total_chars: usize,
}

impl TextStats {
    fn from_lines(lines: &[Vec<Word>]) -> Self {
        let mut stats = Self::default();
        for line in lines {
            for word in line {
                for c in word.text.chars() {
                    if c.is_whitespace() {
                        continue;
                    }
                    stats.total_chars += 1;
                    match c as u32 {
                        0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D => stats.kana += 1,
                        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => stats.hangul += 1,
                        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => stats.han += 1,
                        0x0400..=0x04FF => stats.cyrillic += 1,
                        0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F
                            if c.is_alphabetic() =>
                        {
                            stats.latin += 1;
                        }
                        _ if c.is_ascii_digit() => stats.digits += 1,
                        _ if c.is_alphabetic() => stats.other_alpha += 1,
                        _ => {}
                    }
                }
            }
        }
        stats
    }

    fn dominant_script(&self) -> Option<OcrScript> {
        let east_asian = if self.kana > 0 && self.kana * 4 >= self.han {
            OcrScript::Kana
        } else {
            OcrScript::Han
        };
        [
            (OcrScript::Latin, self.latin),
            (OcrScript::Other, self.other_alpha),
            (OcrScript::Cyrillic, self.cyrillic),
            (OcrScript::Hangul, self.hangul * 3),
            (east_asian, (self.han + self.kana) * 3),
        ]
        .into_iter()
        .filter(|&(_, weight)| weight > 0)
        .max_by_key(|&(_, weight)| weight)
        .map(|(script, _)| script)
    }

    fn score_for(&self, tag: &str) -> (usize, u8, usize, usize, usize) {
        let engine_script = tag_script(tag);
        let matches_dominant = self.dominant_script() == Some(engine_script);
        let script_points = self.han * 3
            + self.kana * 4
            + self.hangul * 3
            + self.cyrillic * 2
            + self.latin * 2
            + self.other_alpha * 2;
        let bonus = if matches_dominant { 6 } else { 0 };
        (
            script_points + bonus,
            u8::from(matches_dominant),
            script_points,
            self.digits,
            self.total_chars,
        )
    }
}

fn pick_best_candidate(candidates: Vec<(String, Vec<Vec<Word>>)>) -> Option<Recognized> {
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        let (tag, lines) = candidates.into_iter().next()?;
        return Some(Recognized {
            lines,
            language: Some(tag),
        });
    }
    let mut best_index = 0;
    let mut best_score = TextStats::from_lines(&candidates[0].1).score_for(&candidates[0].0);
    for (index, (tag, lines)) in candidates.iter().enumerate().skip(1) {
        let score = TextStats::from_lines(lines).score_for(tag);
        // Strictly greater preserves candidate priority on exact ties.
        if score > best_score {
            best_score = score;
            best_index = index;
        }
    }
    let (tag, lines) = candidates.into_iter().nth(best_index)?;
    Some(Recognized {
        lines,
        language: Some(tag),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines_from(words: &[&str]) -> Vec<Vec<Word>> {
        if words.is_empty() {
            return Vec::new();
        }
        vec![words
            .iter()
            .enumerate()
            .map(|(i, text)| Word {
                text: (*text).into(),
                rect: [(i * 40) as f32, 10.0, 36.0, 20.0],
            })
            .collect()]
    }

    #[test]
    fn auto_mode_covers_distinct_installed_scripts_with_hints_first() {
        let installed: Vec<String> = ["en-US", "zh-Hans-CN", "ja", "de-DE"]
            .into_iter()
            .map(String::from)
            .collect();
        let (primary, fallback) =
            plan_candidates("auto", &["en", "zh-Hans"], true, &installed, Some("zh-Hans-CN"));
        assert_eq!(primary, vec!["en-US", "zh-Hans-CN", "ja"]);
        assert!(fallback.is_empty());
    }

    #[test]
    fn explicit_language_in_two_way_mode_includes_other_side_of_pair() {
        let installed: Vec<String> = ["en-US", "zh-Hans-CN"]
            .into_iter()
            .map(String::from)
            .collect();
        let (primary, fallback) = plan_candidates(
            "en-US",
            &["en", "zh-Hans"],
            true,
            &installed,
            Some("zh-Hans-CN"),
        );
        assert_eq!(primary, vec!["en-US", "zh-Hans-CN"]);
        assert!(fallback.is_empty());
    }

    #[test]
    fn explicit_language_in_one_way_mode_uses_fallback_only_when_empty() {
        let installed: Vec<String> = ["en-US", "zh-Hans-CN", "ja"]
            .into_iter()
            .map(String::from)
            .collect();
        let (primary, fallback) =
            plan_candidates("en-US", &["zh-Hans"], false, &installed, Some("zh-Hans-CN"));
        assert_eq!(primary, vec!["en-US"]);
        assert_eq!(fallback, vec!["zh-Hans-CN", "ja"]);
    }

    #[test]
    fn picks_chinese_pack_for_chinese_and_mixed_screenshots() {
        let pure_chinese = pick_best_candidate(vec![
            ("en-US".into(), lines_from(&["I"])),
            ("zh-Hans-CN".into(), lines_from(&["目标", "语言", "简体", "中文"])),
        ])
        .unwrap();
        assert_eq!(pure_chinese.language.as_deref(), Some("zh-Hans-CN"));

        let mixed = pick_best_candidate(vec![
            ("en-US".into(), lines_from(&["Save"])),
            ("zh-Hans-CN".into(), lines_from(&["点击", "Save", "保存", "设置"])),
        ])
        .unwrap();
        assert_eq!(mixed.language.as_deref(), Some("zh-Hans-CN"));

        let single_han = pick_best_candidate(vec![
            ("en-US".into(), lines_from(&["I"])),
            ("zh-Hans-CN".into(), lines_from(&["开"])),
        ])
        .unwrap();
        assert_eq!(single_han.language.as_deref(), Some("zh-Hans-CN"));
    }

    #[test]
    fn picks_english_pack_for_english_even_with_stray_cjk_noise() {
        let pure_english = pick_best_candidate(vec![
            ("zh-Hans-CN".into(), lines_from(&["一", "Settings", "Options"])),
            ("en-US".into(), lines_from(&["Settings", "Options"])),
        ])
        .unwrap();
        assert_eq!(pure_english.language.as_deref(), Some("en-US"));
    }

    #[test]
    fn distinguishes_japanese_and_chinese_packs() {
        let japanese = pick_best_candidate(vec![
            ("zh-Hans-CN".into(), lines_from(&["設定", "開"])),
            ("ja".into(), lines_from(&["設定", "を", "開", "く"])),
        ])
        .unwrap();
        assert_eq!(japanese.language.as_deref(), Some("ja"));

        let chinese = pick_best_candidate(vec![
            ("ja".into(), lines_from(&["打开", "设置"])),
            ("zh-Hans-CN".into(), lines_from(&["打开", "设置"])),
        ])
        .unwrap();
        assert_eq!(chinese.language.as_deref(), Some("zh-Hans-CN"));
    }

    #[test]
    fn distinguishes_simplified_and_traditional_chinese_hints() {
        let installed: Vec<String> = ["zh-Hans-CN", "zh-Hant-TW"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            match_installed_tag("zh-Hans", &installed).as_deref(),
            Some("zh-Hans-CN")
        );
        assert_eq!(
            match_installed_tag("zh-Hant", &installed).as_deref(),
            Some("zh-Hant-TW")
        );
    }
}
