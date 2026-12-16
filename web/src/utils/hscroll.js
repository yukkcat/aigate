/**
 * Cross-browser smooth horizontal scroll helpers for single-row chip strips.
 * Supports:
 * - Native touch & trackpad horizontal swipe (Safari / Chrome / Firefox / Edge)
 * - Desktop mouse-wheel vertical-to-horizontal scrolling (with Firefox deltaMode normalization
 *   and smart edge release so normal vertical page scrolling is never trapped)
 * - Edge overflow detection for CSS fade masks
 */

export function onHScrollWheel(ev) {
  const el = ev.currentTarget;
  if (!el) return;
  const maxScroll = el.scrollWidth - el.clientWidth;
  if (maxScroll <= 2) return;

  // Preserve native horizontal gestures (trackpad / tilt wheel / Shift+Wheel)
  if (Math.abs(ev.deltaX) >= Math.abs(ev.deltaY) && ev.deltaX !== 0) {
    return;
  }

  let delta = ev.deltaY;
  if (!delta) return;
  if (ev.deltaMode === 1) {
    delta *= 28;
  } else if (ev.deltaMode === 2) {
    delta *= Math.max(120, el.clientWidth * 0.8);
  }

  const atLeft = el.scrollLeft <= 1;
  const atRight = el.scrollLeft >= maxScroll - 1;
  if ((delta < 0 && atLeft) || (delta > 0 && atRight)) {
    return;
  }

  ev.preventDefault();
  el.scrollLeft = Math.max(0, Math.min(maxScroll, el.scrollLeft + delta));
}

export function measureHScrollMask(el) {
  if (!el) return { left: false, right: false };
  const maxScroll = el.scrollWidth - el.clientWidth;
  if (maxScroll <= 2) return { left: false, right: false };
  return {
    left: el.scrollLeft > 4,
    right: el.scrollLeft < maxScroll - 4,
  };
}

export function scrollActiveChipIntoView(ev) {
  const btn = ev?.currentTarget;
  if (btn && typeof btn.scrollIntoView === "function") {
    try {
      btn.scrollIntoView({ behavior: "smooth", inline: "nearest", block: "nearest" });
    } catch (_) {
      btn.scrollIntoView(false);
    }
  }
}
