(() => {
  function extractCourseTitle() {
    const header = document.querySelector('h1[data-purpose="course-header-title"]');
    const headerText = header?.textContent?.trim();
    if (headerText) {
      return headerText;
    }

    const docTitle = document.title.trim();
    const cleaned = docTitle.replace(/\s*[|\-]\s*Udemy(?:\s+Business)?$/i, "").trim();
    return cleaned || docTitle;
  }

  function extractPageContext() {
    const url = window.location.href;
    const segments = window.location.pathname.split("/").filter(Boolean);
    const courseIdx = segments.findIndex((segment) => segment.toLowerCase() === "course");
    const courseSlug = courseIdx !== -1 && segments[courseIdx + 1] ? segments[courseIdx + 1] : null;

    const lectureMatch = window.location.pathname.match(/\/learn\/lecture\/(\d+)/i);
    const parsedLectureId = lectureMatch ? Number.parseInt(lectureMatch[1], 10) : null;
    const lectureId = Number.isInteger(parsedLectureId) && parsedLectureId > 0 ? parsedLectureId : null;

    return {
      url,
      title: extractCourseTitle(),
      courseSlug,
      lectureId,
      isCoursePage: Boolean(courseSlug),
    };
  }

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (message?.type !== "GET_PAGE_CONTEXT") {
      return false;
    }
    sendResponse(extractPageContext());
    return false;
  });
})();
