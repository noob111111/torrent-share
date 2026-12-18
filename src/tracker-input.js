export function isTrackerListAddress(input) {
  try {
    const url = new URL(input);
    return url.protocol === "https:" &&
      (url.pathname.toLowerCase().endsWith(".txt") || /\/trackerslist(?:\/|$)/i.test(url.pathname));
  } catch {
    return false;
  }
}
