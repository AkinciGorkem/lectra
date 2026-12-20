use std::collections::{HashMap, HashSet};

use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::{
    drm, webview, LectureAssetType, ParsedCourse, ParsedCurriculum, ParsedLecture, ParsedSection,
};
use crate::error::{AppError, AppResult};

const MAX_PAGES: usize = 10_000;
const MAX_SAFE_ID: i64 = (1 << 53) - 1;

#[derive(Deserialize)]
pub(super) struct Page {
    pub results: Vec<Value>,
    #[serde(default)]
    pub next: Value,
}

pub(super) fn decode_page(status: u16, body: &str, endpoint: &str) -> AppResult<Page> {
    if status == 429 {
        return Err(webview::session_error(
            "Udemy rate-limited the request (HTTP 429). Wait and retry later.",
        ));
    }
    if matches!(status, 401 | 403) {
        return Err(webview::session_error(&format!(
            "Udemy rejected the {endpoint} request (HTTP {status})."
        )));
    }
    if !(200..300).contains(&status) {
        return Err(AppError::Sync(format!(
            "Udemy {endpoint} request returned HTTP {status}."
        )));
    }
    if !body.trim_start().starts_with('{') {
        return Err(webview::session_error(
            "Udemy did not return an API object.",
        ));
    }
    serde_json::from_str(body).map_err(|_| {
        webview::session_error("Udemy API response did not contain a valid results array.")
    })
}

pub(super) struct Cursor {
    visited: HashSet<Url>,
    endpoint: Url,
}

impl Cursor {
    pub fn new(initial: &Url) -> Self {
        Self {
            visited: HashSet::from([initial.clone()]),
            endpoint: initial.clone(),
        }
    }

    pub fn next(&mut self, current: &Url, next: Value) -> AppResult<Option<Url>> {
        let raw = match &next {
            Value::Null => return Ok(None),
            Value::String(raw) if raw.trim().is_empty() => return Ok(None),
            Value::String(raw) => raw.trim(),
            _ => {
                return Err(AppError::Sync(
                    "Udemy returned a non-string page cursor.".into(),
                ))
            }
        };
        let mut url = current
            .join(raw)
            .map_err(|_| AppError::Sync("Udemy returned an invalid page cursor.".into()))?;
        let canonical = self.endpoint.path();
        if !webview::secure_origin(&url)
            || url.origin() != self.endpoint.origin()
            || url.fragment().is_some()
            || (url.path() != canonical && Some(url.path()) != canonical.strip_suffix('/'))
        {
            return Err(AppError::Sync(
                "Udemy returned a page cursor outside the requested endpoint.".into(),
            ));
        }
        if url.path() != canonical {
            url.set_path(canonical);
        }
        if self.visited.len() == MAX_PAGES || !self.visited.insert(url.clone()) {
            return Err(AppError::Sync(
                "Udemy pagination repeated a page or exceeded 10,000 pages.".into(),
            ));
        }
        Ok(Some(url))
    }
}

fn text(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn integer(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn remote_id(value: Option<&Value>) -> Option<i64> {
    integer(value?).filter(|id| (1..=MAX_SAFE_ID).contains(id))
}

fn nonnegative(value: Option<&Value>) -> Option<i64> {
    integer(value?).filter(|value| *value >= 0)
}

fn metric(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(|v| v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()))
        .filter(|v| v.is_finite() && *v >= 0.0)
}

const DURATION: u8 = 1;
const RATING: u8 = 2;
const COMPLETION: u8 = 4;

fn parse_instructor_names(course: &Value) -> Option<String> {
    let mut names = String::new();
    for instructor in course.get("visible_instructors")?.as_array()? {
        if let Some(name) =
            text(instructor.get("display_name")).or_else(|| text(instructor.get("title")))
        {
            if !names.is_empty() {
                names.push_str(", ");
            }
            names.push_str(name);
        }
    }
    (!names.is_empty()).then_some(names)
}

fn parse_course_item(item: &Value) -> Option<ParsedCourse> {
    let course = item.as_object()?.get("course").unwrap_or(item);
    let id = remote_id(course.get("id"))?;
    let duration = metric(course.get("estimated_content_length"))
        .map(|minutes| (minutes * 60.0).round())
        .filter(|seconds| *seconds < i64::MAX as f64);
    let rating = metric(course.get("avg_rating_recent"));
    let completion = metric(course.get("completion_ratio"));
    Some(ParsedCourse {
        id,
        title: text(course.get("title")).unwrap_or_default().into(),
        remote_course_path: text(course.get("url"))
            .and_then(|url| super::course_route::catalog_path_from_api(url, id)),
        instructor_name: parse_instructor_names(course),
        thumbnail_url: text(course.get("image_480x270")).map(str::to_owned),
        total_duration_sec: duration.unwrap_or_default() as i64,
        avg_rating: rating.unwrap_or_default(),
        completion_ratio: completion.unwrap_or_default(),
        metric_presence: (DURATION * u8::from(duration.is_some()))
            | (RATING * u8::from(rating.is_some()))
            | (COMPLETION * u8::from(completion.is_some())),
        is_drm_flagged: drm::detect_course_drm(item),
        drm_explicitly_clear: drm::course_explicitly_clear(item),
    })
}

#[derive(Default)]
pub(super) struct CoursePages {
    pub courses: Vec<ParsedCourse>,
    indexes: HashMap<i64, usize>,
    pub invalid: usize,
}

impl CoursePages {
    pub fn parse(&mut self, results: &[Value], endpoint: &str, page: usize) {
        for (row, item) in results.iter().enumerate() {
            if let Some(course) = parse_course_item(item) {
                self.insert(course);
            } else {
                self.invalid += 1;
                tracing::warn!(
                    endpoint,
                    page,
                    row = row + 1,
                    "skipping course with malformed identity"
                );
            }
        }
    }

    pub fn append(&mut self, other: Self) {
        self.invalid += other.invalid;
        for course in other.courses {
            self.insert(course);
        }
    }

    fn insert(&mut self, course: ParsedCourse) {
        use std::collections::hash_map::Entry;
        match self.indexes.entry(course.id) {
            Entry::Vacant(slot) => {
                slot.insert(self.courses.len());
                self.courses.push(course);
            }
            Entry::Occupied(slot) => {
                let first = &mut self.courses[*slot.get()];
                if first.title.is_empty() {
                    first.title = course.title;
                }
                if first.remote_course_path.is_none() {
                    first.remote_course_path = course.remote_course_path;
                }
                if first.instructor_name.is_none() {
                    first.instructor_name = course.instructor_name;
                }
                if first.thumbnail_url.is_none() {
                    first.thumbnail_url = course.thumbnail_url;
                }
                if first.metric_presence & DURATION == 0 {
                    first.total_duration_sec = course.total_duration_sec;
                }
                if first.metric_presence & RATING == 0 {
                    first.avg_rating = course.avg_rating;
                }
                if first.metric_presence & COMPLETION == 0 {
                    first.completion_ratio = course.completion_ratio;
                }
                first.is_drm_flagged |= course.is_drm_flagged;
                first.drm_explicitly_clear |= course.drm_explicitly_clear;
                first.metric_presence |= course.metric_presence;
            }
        }
    }

    pub fn finalize(mut self) -> Vec<ParsedCourse> {
        for course in &mut self.courses {
            if course.title.is_empty() {
                course.title.push_str("Untitled");
            }
        }
        self.courses
    }
}

fn classify_lecture_asset_type(item_class: &str, item: &Value, asset: &Value) -> LectureAssetType {
    match item_class {
        "quiz" => {
            if text(item.get("type")).is_some_and(|v| v.eq_ignore_ascii_case("coding-problem")) {
                LectureAssetType::CodingExercise
            } else {
                LectureAssetType::Quiz
            }
        }
        "practice" => LectureAssetType::CodingExercise,
        _ => match text(asset.get("asset_type"))
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "video" | "videomashup" => LectureAssetType::Video,
            "quiz" => LectureAssetType::Quiz,
            "codingexercise" | "practice" => LectureAssetType::CodingExercise,
            _ => LectureAssetType::Article,
        },
    }
}

#[derive(Default)]
pub(super) struct CurriculumPages {
    pub curriculum: ParsedCurriculum,
    current_section: Option<i64>,
    sections: HashSet<i64>,
    lectures: HashMap<(i64, &'static str), usize>,
    encounter: i64,
}

impl CurriculumPages {
    pub fn parse_curriculum_page(
        &mut self,
        results: &[Value],
        course_drm: bool,
        page: usize,
    ) -> AppResult<()> {
        for (row, item) in results.iter().enumerate() {
            self.encounter += 1;
            let class = match text(item.get("_class"))
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("chapter") => "chapter",
                Some("lecture") => "lecture",
                Some("quiz") => "quiz",
                Some("practice") => "practice",
                Some("asset") => "asset",
                _ => {
                    self.curriculum.authoritative = false;
                    tracing::debug!(page, row = row + 1, "ignoring unknown curriculum class");
                    continue;
                }
            };
            let id = remote_id(item.get("id")).ok_or_else(|| {
                AppError::Sync(format!(
                    "Invalid {class} identity on curriculum page {page}, row {}.",
                    row + 1
                ))
            })?;
            let object_index = nonnegative(item.get("object_index")).unwrap_or(self.encounter);
            let title = text(item.get("title")).unwrap_or("Untitled");
            if class == "chapter" {
                self.current_section = Some(id);
                if self.sections.insert(id) {
                    self.curriculum.sections.push(ParsedSection {
                        id,
                        object_index,
                        title: title.into(),
                    });
                }
                continue;
            }
            let is_drm_protected = drm::detect_lecture_drm(item, course_drm);
            if let Some(index) = self.lectures.get(&(id, class)) {
                let prior = &mut self.curriculum.lectures[*index];
                if is_drm_protected {
                    prior.is_drm_protected = true;
                    prior.stream_url_cache = None;
                }
                continue;
            }
            let section_id = *self.current_section.get_or_insert_with(|| {
                self.curriculum.sections.push(ParsedSection {
                    id: 0,
                    object_index: 0,
                    title: "General".into(),
                });
                0
            });
            let asset = if class == "asset" {
                item
            } else {
                item.get("asset").unwrap_or(&Value::Null)
            };
            self.lectures
                .insert((id, class), self.curriculum.lectures.len());
            self.curriculum.lectures.push(ParsedLecture {
                id,
                section_id,
                object_index,
                title: title.into(),
                remote_class: class.into(),
                asset_type: classify_lecture_asset_type(class, item, asset),
                duration_sec: nonnegative(asset.get("time_estimation")).unwrap_or_default(),
                is_drm_protected,
                stream_url_cache: drm::extract_non_drm_stream_url(item, is_drm_protected),
                attachments_json: match item.get("supplementary_assets").and_then(Value::as_array) {
                    Some(assets) => serde_json::to_string(assets)?,
                    None => "[]".into(),
                },
            });
        }
        Ok(())
    }
}
