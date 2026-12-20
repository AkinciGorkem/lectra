(() => {
  const domain = "udemy.com";
  const blocked = new Set(["trk", "analytics", "events", "pixel"]);
  const dnsLabel = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
  const locale = /^[a-z]{2}(?:-[a-z]{2})?$/i;

  function positiveDecimal(raw) {
    if (!raw || /[^0-9]/.test(raw)) return null;
    return raw.replace(/^0+/, "") || null;
  }

  globalThis.lectraParseCourseUrl = (rawUrl) => {
    if (typeof rawUrl !== "string") return null;
    let url;
    try {
      url = new URL(rawUrl.trim());
    } catch {
      return null;
    }
    if (url.protocol !== "https:" || url.username || url.password || url.port) return null;
    const host = url.hostname;
    if (host !== domain) {
      if (!host.endsWith(`.${domain}`)) return null;
      const label = host.slice(0, -(domain.length + 1));
      if (!dnsLabel.test(label) || blocked.has(label)) return null;
    }

    const parts = url.pathname.split("/");
    let i = locale.test(parts[1]) ? 2 : 1;
    if (parts[i++]?.toLowerCase() !== "course") return null;
    let courseSlug = parts[i++];
    if (!courseSlug || /%2f|%5c/i.test(courseSlug)) return null;
    if (courseSlug.toLowerCase() === "draft") {
      const id = positiveDecimal(parts[i++]);
      if (!id) return null;
      courseSlug = `draft/${id}`;
    }

    let lectureId = null;
    if (
      (parts.length === i + 3 || (parts.length === i + 4 && parts[i + 3] === "")) &&
      parts[i].toLowerCase() === "learn" && parts[i + 1].toLowerCase() === "lecture"
    ) {
      const id = Number(positiveDecimal(parts[i + 2]));
      if (Number.isSafeInteger(id) && id > 0) lectureId = id;
    }
    return { url: url.href, courseSlug, lectureId };
  };
})();
