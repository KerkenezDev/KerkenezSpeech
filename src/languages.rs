#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupportedLanguage {
    pub code: &'static str,
    pub display_name: &'static str,
    pub native_name: &'static str,
    pub region: &'static str,
    pub is_popular: bool,
}

impl SupportedLanguage {
    pub fn full_title(&self) -> String {
        if self.native_name.is_empty() || self.native_name == self.display_name {
            self.display_name.to_string()
        } else {
            format!("{} ({})", self.display_name, self.native_name)
        }
    }

    pub fn short_display(&self) -> &str {
        self.display_name
            .split('(')
            .next()
            .unwrap_or(self.display_name)
            .trim()
    }
}

pub const ALL_LANGUAGES: &[SupportedLanguage] = &[
    SupportedLanguage { code: "auto", display_name: "Auto Detect (Multilingual)", native_name: "Automatic Detection", region: "Global", is_popular: true },
    SupportedLanguage { code: "en-US", display_name: "English (United States)", native_name: "English (US)", region: "Americas", is_popular: true },
    SupportedLanguage { code: "en-GB", display_name: "English (United Kingdom)", native_name: "English (UK)", region: "Europe", is_popular: true },
    SupportedLanguage { code: "es-ES", display_name: "Spanish (Spain)", native_name: "Español (España)", region: "Europe", is_popular: true },
    SupportedLanguage { code: "es-US", display_name: "Spanish (Latin America)", native_name: "Español (Latinoamérica)", region: "Americas", is_popular: true },
    SupportedLanguage { code: "fr-FR", display_name: "French (France)", native_name: "Français", region: "Europe", is_popular: true },
    SupportedLanguage { code: "fr-CA", display_name: "French (Canada)", native_name: "Français (Canada)", region: "Americas", is_popular: false },
    SupportedLanguage { code: "de-DE", display_name: "German", native_name: "Deutsch", region: "Europe", is_popular: true },
    SupportedLanguage { code: "it-IT", display_name: "Italian", native_name: "Italiano", region: "Europe", is_popular: true },
    SupportedLanguage { code: "pt-BR", display_name: "Portuguese (Brazil)", native_name: "Português (Brasil)", region: "Americas", is_popular: true },
    SupportedLanguage { code: "pt-PT", display_name: "Portuguese (Portugal)", native_name: "Português (Portugal)", region: "Europe", is_popular: false },
    SupportedLanguage { code: "zh-CN", display_name: "Chinese (Simplified)", native_name: "中文 (简体)", region: "Asia", is_popular: true },
    SupportedLanguage { code: "ja-JP", display_name: "Japanese", native_name: "日本語", region: "Asia", is_popular: true },
    SupportedLanguage { code: "ko-KR", display_name: "Korean", native_name: "한국어", region: "Asia", is_popular: true },
    SupportedLanguage { code: "ar-AR", display_name: "Arabic", native_name: "العربية", region: "Middle East", is_popular: true },
    SupportedLanguage { code: "ru-RU", display_name: "Russian", native_name: "Русский", region: "Europe/Asia", is_popular: true },
    SupportedLanguage { code: "hi-IN", display_name: "Hindi", native_name: "हिन्दी", region: "Asia", is_popular: true },
    SupportedLanguage { code: "tr-TR", display_name: "Turkish", native_name: "Türkçe", region: "Europe/Asia", is_popular: true },
    SupportedLanguage { code: "vi-VN", display_name: "Vietnamese", native_name: "Tiếng Việt", region: "Asia", is_popular: true },
    SupportedLanguage { code: "uk-UA", display_name: "Ukrainian", native_name: "Українська", region: "Europe", is_popular: false },
    SupportedLanguage { code: "pl-PL", display_name: "Polish", native_name: "Polski", region: "Europe", is_popular: false },
    SupportedLanguage { code: "nl-NL", display_name: "Dutch", native_name: "Nederlands", region: "Europe", is_popular: false },
    SupportedLanguage { code: "sv-SE", display_name: "Swedish", native_name: "Svenska", region: "Europe", is_popular: false },
    SupportedLanguage { code: "da-DK", display_name: "Danish", native_name: "Dansk", region: "Europe", is_popular: false },
    SupportedLanguage { code: "fi-FI", display_name: "Finnish", native_name: "Suomi", region: "Europe", is_popular: false },
    SupportedLanguage { code: "nb-NO", display_name: "Norwegian (Bokmål)", native_name: "Norsk Bokmål", region: "Europe", is_popular: false },
    SupportedLanguage { code: "nn-NO", display_name: "Norwegian (Nynorsk)", native_name: "Norsk Nynorsk", region: "Europe", is_popular: false },
    SupportedLanguage { code: "cs-CZ", display_name: "Czech", native_name: "Čeština", region: "Europe", is_popular: false },
    SupportedLanguage { code: "el-GR", display_name: "Greek", native_name: "Ελληνικά", region: "Europe", is_popular: false },
    SupportedLanguage { code: "ro-RO", display_name: "Romanian", native_name: "Română", region: "Europe", is_popular: false },
    SupportedLanguage { code: "hu-HU", display_name: "Hungarian", native_name: "Magyar", region: "Europe", is_popular: false },
    SupportedLanguage { code: "sk-SK", display_name: "Slovak", native_name: "Slovenčina", region: "Europe", is_popular: false },
    SupportedLanguage { code: "sl-SL", display_name: "Slovenian", native_name: "Slovenščina", region: "Europe", is_popular: false },
    SupportedLanguage { code: "bg-BG", display_name: "Bulgarian", native_name: "Български", region: "Europe", is_popular: false },
    SupportedLanguage { code: "hr-HR", display_name: "Croatian", native_name: "Hrvatski", region: "Europe", is_popular: false },
    SupportedLanguage { code: "lt-LT", display_name: "Lithuanian", native_name: "Lietuvių", region: "Europe", is_popular: false },
    SupportedLanguage { code: "lv-LV", display_name: "Latvian", native_name: "Latviešu", region: "Europe", is_popular: false },
    SupportedLanguage { code: "et-EE", display_name: "Estonian", native_name: "Eesti", region: "Europe", is_popular: false },
    SupportedLanguage { code: "he-IL", display_name: "Hebrew", native_name: "עברית", region: "Middle East", is_popular: false },
    SupportedLanguage { code: "th-TH", display_name: "Thai", native_name: "ไทย", region: "Asia", is_popular: false },
];

pub const ZIPFORMER_EN_LANGUAGES: &[SupportedLanguage] = &[
    SupportedLanguage { code: "en-US", display_name: "English (United States)", native_name: "English (US)", region: "Americas", is_popular: true },
];

pub const ZIPFORMER_BILINGUAL_LANGUAGES: &[SupportedLanguage] = &[
    SupportedLanguage { code: "auto", display_name: "Auto Detect (Chinese / English)", native_name: "自动检测", region: "Global", is_popular: true },
    SupportedLanguage { code: "zh-CN", display_name: "Chinese (Simplified)", native_name: "中文 (简体)", region: "Asia", is_popular: true },
    SupportedLanguage { code: "en-US", display_name: "English (United States)", native_name: "English (US)", region: "Americas", is_popular: true },
];

pub fn get_supported_languages(model_id: &str) -> &'static [SupportedLanguage] {
    match model_id.to_ascii_lowercase().as_str() {
        "zipformer-en" => ZIPFORMER_EN_LANGUAGES,
        "zipformer-bilingual" => ZIPFORMER_BILINGUAL_LANGUAGES,
        _ => ALL_LANGUAGES,
    }
}

pub fn normalize_language_for_model(model_id: &str, requested: &str) -> String {
    let supported = get_supported_languages(model_id);
    if requested.trim().is_empty() {
        return supported[0].code.to_string();
    }

    if let Some(exact) = supported
        .iter()
        .find(|l| l.code.eq_ignore_ascii_case(requested))
    {
        return exact.code.to_string();
    }

    let short = requested.split('-').next().unwrap_or("").to_ascii_lowercase();
    if !short.is_empty()
        && let Some(m) = supported
            .iter()
            .find(|l| l.code.to_ascii_lowercase().starts_with(&short))
    {
        return m.code.to_string();
    }

    supported[0].code.to_string()
}

pub fn find_by_code(code: &str) -> &'static SupportedLanguage {
    if code.trim().is_empty() {
        return &ALL_LANGUAGES[0];
    }

    if let Some(m) = ALL_LANGUAGES
        .iter()
        .find(|l| l.code.eq_ignore_ascii_case(code))
    {
        return m;
    }

    let short = code.split('-').next().unwrap_or("").to_ascii_lowercase();
    if !short.is_empty()
        && let Some(m) = ALL_LANGUAGES
            .iter()
            .find(|l| l.code.to_ascii_lowercase().starts_with(&short))
    {
        return m;
    }

    &ALL_LANGUAGES[0]
}
