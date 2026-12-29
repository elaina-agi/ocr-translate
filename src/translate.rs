//! Translation direction, batching, dictionary enrichment, and OpenAI-compatible vision API.

use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    config::{volcengine_credentials, AppConfig, TranslationMode},
    dictionary, free_translate, language, layout, net, volcengine, windows_ocr,
};

const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct TranslationResult {
    pub source_text: String,
    pub translated_text: String,
    /// Block positions and translations for painting the result over the screenshot.
    pub layout: Option<Arc<layout::ImageLayout>>,
    /// Phonetics and parts of speech when the source is a single English word.
    pub dictionary: Option<Arc<dictionary::Entry>>,
    /// Windows OCR language tag that actually recognized this screenshot, when known.
    #[serde(default)]
    pub ocr_language: Option<String>,
}

impl TranslationResult {
    /// The main window needs only text; the file remains available for retranslation.
    pub fn release_unused_image(&mut self, popup_open: bool, busy: bool) {
        if !popup_open && !busy {
            self.layout = None;
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum RequestResult {
    Source(String),
    Success(TranslationResult),
    Error(String),
}

/// The language to translate `source` into. With two-way translation, text written in the
/// target language's script goes into the second language and anything else into the target
/// language. `None` when that cannot be told: the text has no letters, or a vision model's
/// free-form target language is not one whose script is known here.
pub fn target_for<'a>(config: &'a AppConfig, source: &str) -> Option<&'a str> {
    if !config.two_way {
        return Some(&config.target_language);
    }
    let target =
        free_translate::target_code(&config.target_language, TranslationMode::Google).ok()?;
    let script = language::dominant(source)?;
    Some(if script == language::Script::of(target) {
        &config.second_language
    } else {
        &config.target_language
    })
}

/// The settings for translating `source`, its target language settled. Two-way translation
/// stays on only while the direction is open, for a vision model to settle from the image.
pub fn directed(config: &AppConfig, source: &str) -> AppConfig {
    let mut directed = config.clone();
    if let Some(target) = target_for(config, source) {
        directed.target_language = target.to_owned();
        directed.two_way = false;
    }
    directed
}

/// The target language as a vision model prompt puts it, leaving an open direction to the model.
pub fn vision_target(config: &AppConfig) -> String {
    if config.two_way {
        format!(
            "{0}（如果原文本身就是{0}，则翻译成{1}）",
            config.target_language, config.second_language
        )
    } else {
        config.target_language.clone()
    }
}

/// Connects to the server a capture will be translated by while the user is still selecting.
pub fn warm_up_translation(config: &AppConfig) {
    let url = match config.mode {
        TranslationMode::Tencent => free_translate::TENCENT_URL.to_owned(),
        TranslationMode::Google => free_translate::GOOGLE_URL.to_owned(),
        TranslationMode::Volcengine => format!("https://{}/", volcengine::TRANSLATE_HOST),
        TranslationMode::Vision => config.api_url.trim().to_owned(),
    };
    if url.starts_with("https://") || url.starts_with("http://") {
        net::warm_up(url);
    }
}

/// Translates each text separately, returning one translation per input in order. All of them
/// go in the one direction their combined text calls for.
pub fn translate_many_cancellable(
    config: &AppConfig,
    texts: &[String],
    cancelled: &AtomicBool,
) -> Result<Vec<String>, String> {
    let config = &directed(config, &texts.join("\n"));
    let check_cancelled = || {
        if cancelled.load(Ordering::Acquire) {
            Err("任务已被新的请求替换。".to_string())
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    match config.mode {
        TranslationMode::Volcengine => {
            let target = free_translate::target_code(&config.target_language, config.mode)?;
            let (access_key, secret_key) = volcengine_credentials(config);
            let result = volcengine::translate_list(texts, target, &access_key, &secret_key)?;
            check_cancelled()?;
            Ok(result)
        }
        TranslationMode::Vision => {
            let mut translations = Vec::with_capacity(texts.len());
            for text in texts {
                check_cancelled()?;
                translations.push(translate_text(config, text)?);
            }
            Ok(translations)
        }
        TranslationMode::Tencent | TranslationMode::Google => {
            let mut translations = Vec::with_capacity(texts.len());
            let mut start = 0;
            while start < texts.len() {
                check_cancelled()?;
                let mut end = start + 1;
                let mut length = texts[start].len();
                while end < texts.len() && length + texts[end].len() < 1500 {
                    length += texts[end].len() + 1;
                    end += 1;
                }
                translations.extend(translate_lines(config, &texts[start..end])?);
                check_cancelled()?;
                start = end;
            }
            Ok(translations)
        }
    }
}

/// Joins texts with line breaks in one request. If the provider merges or splits lines, falls
/// back to translating each text on its own, a few at a time.
fn translate_lines(config: &AppConfig, texts: &[String]) -> Result<Vec<String>, String> {
    if texts.len() > 1 {
        let joined =
            free_translate::translate(&texts.join("\n"), &config.target_language, config.mode)?;
        let lines: Vec<String> = joined
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if lines.len() == texts.len() {
            return Ok(lines);
        }
    }
    let mut translations = Vec::with_capacity(texts.len());
    for chunk in texts.chunks(6) {
        let results: Vec<Result<String, String>> = thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|text| scope.spawn(|| translate_text(config, text)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("翻译任务意外结束。".into()))
                })
                .collect()
        });
        for result in results {
            translations.push(result?);
        }
    }
    Ok(translations)
}

/// Adds dictionary details for a single English word translated into Chinese. A failed lookup
/// leaves the translation as it is.
pub fn with_dictionary(config: &AppConfig, mut result: TranslationResult) -> TranslationResult {
    let target = target_for(config, &result.source_text).unwrap_or(&config.target_language);
    if target.contains('中') && dictionary::is_single_english_word(&result.source_text) {
        result.dictionary = dictionary::lookup(&result.source_text).map(Arc::new);
    }
    result
}

pub fn translate_text(config: &AppConfig, source: &str) -> Result<String, String> {
    let config = &directed(config, source);
    match config.mode {
        TranslationMode::Vision => translate_text_with_vision(config, source),
        TranslationMode::Volcengine => {
            let target = free_translate::target_code(&config.target_language, config.mode)?;
            let (access_key, secret_key) = volcengine_credentials(config);
            volcengine::translate(source, target, &access_key, &secret_key)
        }
        TranslationMode::Tencent | TranslationMode::Google => {
            free_translate::translate(source, &config.target_language, config.mode)
        }
    }
}

#[cfg(test)]
fn translate_image(config: &AppConfig, path: &Path) -> Result<TranslationResult, String> {
    translate_image_with_progress(config, path, |_| {})
}

pub fn translate_image_with_progress(
    config: &AppConfig,
    path: &Path,
    on_source: impl Fn(&str),
) -> Result<TranslationResult, String> {
    validate_image_size(path)?;
    // Position hints improve placement, but vision translation also works without an OCR pack.
    let hints = config.ocr_hint_languages();
    let recognized =
        windows_ocr::recognize_lines_with_hints(path, &config.ocr_language, &hints, config.two_way)
            .ok();
    let ocr_language = recognized.as_ref().and_then(|item| item.language.clone());
    let lines = recognized.map(|item| item.lines).unwrap_or_default();
    let page = layout::ImageLayout::build(path, lines)?;
    let source = page.source_text();
    on_source(&source);
    let config = &directed(config, &source);
    let references: Vec<Value> = page
        .translatable()
        .into_iter()
        .map(|id| {
            let block = &page.blocks[id];
            serde_json::json!({"id": id, "source_text": block.source})
        })
        .collect();
    let bytes = fs::read(path).map_err(|error| format!("读取图片失败：{error}"))?;
    let mime = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "image/png",
    };
    let image_data = format!("data:{mime};base64,{}", STANDARD.encode(bytes));
    let prompt = format!(
        "识别图片中的所有可读文字，并翻译成{}。只返回严格 JSON，不要 Markdown，不要额外说明。\n\
         格式为 {{\"source_text\":\"完整原文\",\"translated_text\":\"完整译文\",\"blocks\":[{{\"id\":0,\"source_text\":\"该块原文\",\"translated_text\":\"该块译文\"}}]}}。\n\
         blocks 按阅读顺序逐块翻译。下面的本地 OCR 参考块只是位置提示，可根据图片纠正识别文字；\
         对每个参考块返回相同的 id 和该块的译文，不要合并不同 id。\n\
         对参考块之外的文字，或参考块为空时，省略 id，返回 bbox:[x,y,width,height] 和 line_count；\
         bbox 是原文文字区域的左上角、宽、高，按整张图片归一化为 0 到 1000（不是右下角坐标），\
         line_count 是该区域的原文行数。不要给同一文字重复返回多个块。\n\
         保留完整原文和译文的换行。数字、价格等无需翻译的内容保持不变。\n本地 OCR 参考块：{}",
        vision_target(config),
        serde_json::to_string(&references).map_err(|error| error.to_string())?
    );
    let response = request_chat_completion(
        config,
        serde_json::json!([
            {"type": "text", "text": prompt},
            {"type": "image_url", "image_url": {"url": image_data}}
        ]),
    )?;
    let mut result = parse_image_translation_response(&response, page)?;
    result.ocr_language = ocr_language;
    Ok(result)
}

fn translate_text_with_vision(config: &AppConfig, source: &str) -> Result<String, String> {
    let prompt = format!(
        "将下面的原文翻译成{}。只返回严格 JSON，不要 Markdown，不要额外说明，格式为 {{\"source_text\":\"原文\",\"translated_text\":\"译文\"}}。原文如下：\n{}",
        vision_target(config),
        source
    );
    Ok(chat_completion(config, Value::String(prompt))?.translated_text)
}

/// Sends one user message to the OpenAI-compatible endpoint and parses the JSON reply.
fn chat_completion(config: &AppConfig, content: Value) -> Result<TranslationResult, String> {
    parse_translation_response(&request_chat_completion(config, content)?)
}

fn request_chat_completion(config: &AppConfig, content: Value) -> Result<String, String> {
    let body = serde_json::json!({
        "model": config.model,
        "temperature": 0,
        "messages": [{
            "role": "user",
            "content": content
        }]
    });
    let response = net::client()?
        .post(&config.api_url)
        .timeout(Duration::from_secs(120))
        .bearer_auth(&config.api_key)
        .json(&body)
        .send()
        .map_err(|error| format!("请求失败：{error}"))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|error| format!("读取响应失败：{error}"))?;
    if !status.is_success() {
        return Err(format!("接口返回 {}：{}", status, compact_error(&text)));
    }
    Ok(text)
}

pub fn validate_image_size(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|error| format!("读取图片信息失败：{error}"))?;
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err("图片超过 20 MB，请先裁剪或压缩后重试。".into());
    }
    Ok(())
}

fn parse_translation_response(text: &str) -> Result<TranslationResult, String> {
    translation_from_value(&parse_model_response(text)?)
}

pub(crate) fn parse_image_translation_response(
    text: &str,
    mut page: layout::ImageLayout,
) -> Result<TranslationResult, String> {
    let mut parsed = parse_model_response(text)?;
    let blocks = parsed["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| serde_json::from_value::<layout::VisionBlock>(block.clone()).ok());
    page.apply_vision_blocks(blocks);
    if parsed["source_text"]
        .as_str()
        .unwrap_or("")
        .trim()
        .is_empty()
        && parsed["original"].as_str().unwrap_or("").trim().is_empty()
    {
        parsed["source_text"] = Value::String(page.source_text());
    }
    if parsed["translated_text"]
        .as_str()
        .unwrap_or("")
        .trim()
        .is_empty()
        && parsed["translation"]
            .as_str()
            .unwrap_or("")
            .trim()
            .is_empty()
        && page.blocks.iter().any(|block| block.translated.is_some())
    {
        parsed["translated_text"] = Value::String(page.translated_text());
    }
    let mut result = translation_from_value(&parsed)?;
    result.layout = Some(Arc::new(page));
    Ok(result)
}

fn parse_model_response(text: &str) -> Result<Value, String> {
    let root: Value =
        serde_json::from_str(text).map_err(|error| format!("接口响应不是有效 JSON：{error}"))?;
    let content = root["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| "接口响应中没有找到模型文本。".to_string())?;
    let clean = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let parsed: Value = serde_json::from_str(clean)
        .or_else(|_| {
            let start = clean.find('{').ok_or(())?;
            let end = clean.rfind('}').ok_or(())?;
            serde_json::from_str(&clean[start..=end]).map_err(|_| ())
        })
        .map_err(|_| "模型返回的内容无法解析为原文和译文。".to_string())?;
    if !parsed.is_object() {
        return Err("模型返回的内容无法解析为原文和译文。".into());
    }
    Ok(parsed)
}

fn translation_from_value(parsed: &Value) -> Result<TranslationResult, String> {
    let source = parsed["source_text"]
        .as_str()
        .or_else(|| parsed["original"].as_str())
        .unwrap_or("");
    let translated = parsed["translated_text"]
        .as_str()
        .or_else(|| parsed["translation"].as_str())
        .unwrap_or("");
    if source.is_empty() && translated.is_empty() {
        return Err("模型返回了空的原文和译文。".into());
    }
    Ok(TranslationResult {
        source_text: source.into(),
        translated_text: translated.into(),
        layout: None,
        dictionary: None,
        ocr_language: None,
    })
}

pub fn compact_error(text: &str) -> String {
    text.replace(['\r', '\n'], " ").chars().take(300).collect()
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;

    pub(crate) fn vision_page() -> layout::ImageLayout {
        layout::ImageLayout {
            width: 200,
            height: 100,
            rgba: [240, 240, 240, 255].repeat(200 * 100),
            blocks: Vec::new(),
            dispersed: false,
        }
    }

    pub(crate) fn model_response(content: Value) -> String {
        serde_json::json!({"choices": [{"message": {"content": content.to_string()}}]}).to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{
        test_helpers::{model_response, vision_page},
        *,
    };

    #[test]
    fn closing_popup_releases_image_but_keeps_text_and_dictionary() {
        let page = Arc::new(vision_page());
        let weak_page = Arc::downgrade(&page);
        let entry = Arc::new(dictionary::Entry {
            ..Default::default()
        });
        let mut result = TranslationResult {
            source_text: "Hello world".into(),
            translated_text: "你好世界".into(),
            layout: Some(page),
            dictionary: Some(entry.clone()),
            ocr_language: None,
        };
        result.release_unused_image(true, false);
        assert!(
            weak_page.upgrade().is_some(),
            "open popup still needs the image"
        );
        result.release_unused_image(false, true);
        assert!(
            weak_page.upgrade().is_some(),
            "active request is not cleaned up"
        );
        result.release_unused_image(false, false);
        assert!(
            weak_page.upgrade().is_none(),
            "last image allocation was freed"
        );
        assert_eq!(result.source_text, "Hello world");
        assert_eq!(result.translated_text, "你好世界");
        assert!(Arc::ptr_eq(result.dictionary.as_ref().unwrap(), &entry));
    }

    #[test]
    fn vision_image_response_maps_blocks_and_derives_missing_full_text() {
        let response = model_response(serde_json::json!({"blocks": [
            {"bbox": [100, 200, 400, 300], "source_text": "Hello world", "translated_text": "你好世界"},
            {"bbox": "bad", "source_text": "Broken", "translated_text": "忽略"}
        ]}));
        let result = parse_image_translation_response(&response, vision_page()).unwrap();
        assert_eq!(result.source_text, "Hello world");
        assert_eq!(result.translated_text, "你好世界");
        let page = result.layout.unwrap();
        assert_eq!(page.blocks.len(), 1);
        assert_eq!(page.blocks[0].rect, [20.0, 20.0, 80.0, 30.0]);
    }

    #[test]
    fn legacy_vision_response_keeps_the_image_and_full_translation() {
        let response = model_response(serde_json::json!({
            "original": "Hello world", "translation": "你好世界",
            "blocks": [{"bbox": [0, 0, 0, 0], "translated_text": "无效位置"}]
        }));
        let result = parse_image_translation_response(&response, vision_page()).unwrap();
        assert_eq!(result.source_text, "Hello world");
        assert_eq!(result.translated_text, "你好世界");
        let page = result.layout.unwrap();
        assert_eq!((page.width, page.height), (200, 100));
        assert!(page.blocks.is_empty());
    }

    #[test]
    fn vision_image_request_uses_one_multimodal_call_without_an_ocr_pack() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let url = format!(
            "http://{}/v1/chat/completions",
            server.local_addr().unwrap()
        );
        let response = model_response(serde_json::json!({
            "source_text": "Hello world", "translated_text": "你好世界",
            "blocks": [{"bbox": [100, 200, 400, 300], "source_text": "Hello world", "translated_text": "你好世界"}]
        }));
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let (mut stream, _) = loop {
                match server.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "mock endpoint was not called");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("mock endpoint failed: {error}"),
                }
            };
            // Accepted sockets can inherit nonblocking mode on Windows.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["model"], "test-vision");
            let content = &request["messages"][0]["content"];
            assert_eq!(content[0]["type"], "text");
            assert!(content[0]["text"].as_str().unwrap().contains("bbox"));
            assert_eq!(content[1]["type"], "image_url");
            assert!(content[1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,"));
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
        });
        let path = std::env::temp_dir().join(format!("ocr-vision-test-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(200, 100, image::Rgba([240, 240, 240, 255]))
            .save(&path)
            .unwrap();
        let config = AppConfig {
            mode: TranslationMode::Vision,
            ocr_language: "invalid-ocr-language".into(),
            api_url: url,
            api_key: "test-key".into(),
            model: "test-vision".into(),
            ..Default::default()
        };
        let result = translate_image(&config, &path);
        let _ = fs::remove_file(path);
        worker.join().unwrap();
        let result = result.unwrap();
        assert_eq!(result.translated_text, "你好世界");
        assert_eq!(
            result.layout.unwrap().blocks[0].rect,
            [20.0, 20.0, 80.0, 30.0]
        );
    }

    #[test]
    fn parses_structured_translation() {
        let response = r#"{"choices":[{"message":{"content":"{\"source_text\":\"Hello\",\"translated_text\":\"你好\"}"}}]}"#;
        let result = parse_translation_response(response).unwrap();
        assert_eq!(result.source_text, "Hello");
        assert_eq!(result.translated_text, "你好");
    }

    #[test]
    fn parses_fenced_translation_with_common_aliases() {
        let response = r#"{"choices":[{"message":{"content":"```json\n{\"original\":\"Good morning\",\"translation\":\"早上好\"}\n```"}}]}"#;
        let result = parse_translation_response(response).unwrap();
        assert_eq!(result.source_text, "Good morning");
        assert_eq!(result.translated_text, "早上好");
    }

    #[test]
    fn rejects_unstructured_model_text() {
        let response = r#"{"choices":[{"message":{"content":"Just a translation"}}]}"#;
        assert!(parse_translation_response(response).is_err());
    }

    #[test]
    fn two_way_translation_turns_text_in_the_target_language_around() {
        let config = AppConfig::default();
        assert_eq!(target_for(&config, "Hello world"), Some("简体中文"));
        assert_eq!(target_for(&config, "こんにちは、世界"), Some("简体中文"));
        assert_eq!(target_for(&config, "你好，世界"), Some("英语"));
        assert_eq!(target_for(&config, "12:30"), None);
        let japanese = AppConfig {
            target_language: "日语".into(),
            second_language: "简体中文".into(),
            ..Default::default()
        };
        assert_eq!(target_for(&japanese, "你好，世界"), Some("日语"));
        assert_eq!(target_for(&japanese, "こんにちは、世界"), Some("简体中文"));
        let one_way = AppConfig {
            two_way: false,
            ..Default::default()
        };
        assert_eq!(target_for(&one_way, "你好，世界"), Some("简体中文"));
    }

    #[test]
    fn directed_settings_settle_the_target_or_leave_it_to_a_vision_model() {
        let config = AppConfig::default();
        let settled = directed(&config, "你好");
        assert_eq!(settled.target_language, "英语");
        assert!(!settled.two_way);
        assert_eq!(vision_target(&settled), "英语");
        // Without recognized text the vision model gets both languages and the rule.
        let open = directed(&config, "");
        assert!(open.two_way);
        assert_eq!(
            vision_target(&open),
            "简体中文（如果原文本身就是简体中文，则翻译成英语）"
        );
        // A free-form target of unknown script leaves the direction to the model as well.
        let custom = AppConfig {
            target_language: "意大利语".into(),
            ..Default::default()
        };
        assert!(directed(&custom, "Ciao a tutti").two_way);
    }

    #[test]
    #[ignore = "uses the live Tencent and Google translation endpoints"]
    fn translates_live_text_both_ways() {
        for mode in [TranslationMode::Tencent, TranslationMode::Google] {
            let config = AppConfig {
                mode,
                ..Default::default()
            };
            let english = translate_text(&config, "你好，世界").unwrap();
            assert!(english.to_lowercase().contains("world"), "{english}");
            let chinese = translate_text(&config, "Good morning, world").unwrap();
            assert!(chinese.contains('世'), "{chinese}");
            let from_japanese = translate_text(&config, "おはようございます、世界").unwrap();
            assert!(from_japanese.contains('世'), "{from_japanese}");
        }
    }
}
