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
    const parsed = globalThis.lectraParseCourseUrl(window.location.href);
    return {
      ...(parsed ?? { url: window.location.href, courseSlug: null, lectureId: null }),
      title: extractCourseTitle(),
      isCoursePage: parsed !== null,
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
