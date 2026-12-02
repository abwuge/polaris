import { expect, type Locator, type Page } from '@playwright/test';

export async function expectUnobstructed(control: Locator, { scroll = true } = {}) {
  await expect(control).toBeVisible();
  if (scroll) await control.scrollIntoViewIfNeeded();
  const problem = await control.evaluate((element) => {
    const rect = element.getBoundingClientRect();
    const epsilon = 0.75;
    const exceeds = (start: number, end: number, min: number, max: number) =>
      start < min - epsilon || end > max + epsilon;
    if (exceeds(rect.left, rect.right, 0, document.documentElement.clientWidth) ||
        exceeds(rect.top, rect.bottom, 0, document.documentElement.clientHeight)) {
      return 'clipped by viewport';
    }
    for (let parent = element.parentElement; parent; parent = parent.parentElement) {
      const style = getComputedStyle(parent);
      const box = parent.getBoundingClientRect();
      const left = box.left + parent.clientLeft;
      const top = box.top + parent.clientTop;
      if ((style.overflowX !== 'visible' && exceeds(rect.left, rect.right, left, left + parent.clientWidth)) ||
          (style.overflowY !== 'visible' && exceeds(rect.top, rect.bottom, top, top + parent.clientHeight))) {
        return `clipped by ${parent.tagName.toLowerCase()}.${[...parent.classList].join('.')}`;
      }
    }
    const describe = (hit: Element | null) => hit
      ? `${hit.localName}${hit.id ? '#' + hit.id : ''}${hit.classList.length ? '.' + [...hit.classList].join('.') : ''}`
      : 'viewport';
    const covered = (hit: Element | null, x: number, y: number) =>
      `covered by ${describe(hit)} at (${Math.round(x)}, ${Math.round(y)})`;
    // Stay inside rounded corners when checking whether the control receives clicks.
    const points = [[0.1, 0.5], [0.5, 0.15], [0.5, 0.5], [0.5, 0.85], [0.9, 0.5]];
    for (const [px, py] of points) {
      const x = rect.left + px * rect.width;
      const y = rect.top + py * rect.height;
      const hit = document.elementFromPoint(x, y);
      if (!element.contains(hit)) return covered(hit, x, y);
    }

    // Check the overlap itself: fixed hit points can miss small layers, and
    // click-through layers do not appear in the normal hit stack.
    const inputStyle = element instanceof HTMLInputElement ? getComputedStyle(element) : null;
    const left = rect.left + (inputStyle ? parseFloat(inputStyle.borderLeftWidth) + parseFloat(inputStyle.paddingLeft) : 0);
    const hasColor = (color: string) => color !== 'transparent' && color !== 'none' && !/^(?:rgba\(.*?,\s*0\)|.*\/\s*0(?:%|\.0+)?\s*\))$/.test(color);
    for (const layer of document.querySelectorAll('*')) {
      if (!(layer instanceof HTMLElement || layer instanceof SVGElement) ||
          element.contains(layer) || layer.contains(element)) continue;
      const box = layer.getBoundingClientRect();
      const geometry = layer instanceof SVGGeometryElement ? layer : null;
      if (!geometry && (box.right <= left || box.left >= rect.right ||
          box.bottom <= rect.top || box.top >= rect.bottom)) continue;
      const style = getComputedStyle(layer);
      if (style.visibility !== 'visible' ||
          !layer.checkVisibility({ opacityProperty: true })) continue;
      const paintsInterior = hasColor(style.backgroundColor) || style.backgroundImage !== 'none' ||
        style.backdropFilter !== 'none';
      const paintsSvgFill = geometry && hasColor(style.fill) && parseFloat(style.fillOpacity) > 0;
      const strokeWidth = geometry && hasColor(style.stroke) && parseFloat(style.strokeOpacity) > 0
        ? parseFloat(style.strokeWidth) : 0;
      if (!paintsInterior && !paintsSvgFill && !strokeWidth) continue;
      const matrix = strokeWidth ? geometry?.getScreenCTM() : null;
      const scaledStroke = matrix && style.vectorEffect !== 'non-scaling-stroke';
      const dx = strokeWidth / 2 * (scaledStroke ? Math.hypot(matrix.a, matrix.c) : 1);
      const dy = strokeWidth / 2 * (scaledStroke ? Math.hypot(matrix.b, matrix.d) : 1);
      const x1 = Math.max(left, box.left - dx), x2 = Math.min(rect.right, box.right + dx);
      const y1 = Math.max(rect.top, box.top - dy), y2 = Math.min(rect.bottom, box.bottom + dy);
      if (x1 >= x2 || y1 >= y2) continue;
      const findCover = () => {
        const fractions = strokeWidth ? [0.5, 0.1, 0.25, 0.75, 0.9] : [0.5];
        for (const fx of fractions) for (const fy of fractions) {
          const x = x1 + (x2 - x1) * fx;
          const y = y1 + (y2 - y1) * fy;
          for (const hit of document.elementsFromPoint(x, y)) {
            if (element.contains(hit)) break;
            if (hit === layer) return covered(layer, x, y);
          }
        }
        return null;
      };
      if (style.pointerEvents !== 'none') {
        const problem = findCover();
        if (problem) return problem;
        continue;
      }
      const old = layer.style.getPropertyValue('pointer-events');
      const priority = layer.style.getPropertyPriority('pointer-events');
      try {
        const modes = paintsInterior ? ['auto'] : [
          ...(paintsSvgFill ? ['visibleFill'] : []),
          ...(strokeWidth ? ['visibleStroke'] : []),
        ];
        for (const mode of modes) {
          layer.style.setProperty('pointer-events', mode, 'important');
          const problem = findCover();
          if (problem) return problem;
        }
      } finally {
        if (old) layer.style.setProperty('pointer-events', old, priority);
        else layer.style.removeProperty('pointer-events');
      }
    }
    return null;
  });
  expect(problem, `${control} must be fully reachable`).toBeNull();
}

export async function expectSearchIconClear(input: Locator, icon: Locator) {
  await expect(input).toBeVisible();
  await expect(icon).toBeVisible();
  const textStart = await input.evaluate((element) => {
    const style = getComputedStyle(element);
    return element.getBoundingClientRect().left + parseFloat(style.borderLeftWidth) + parseFloat(style.paddingLeft);
  });
  const box = (await icon.boundingBox())!;
  expect(box.x + box.width, `${icon} must end before the input text starts`).toBeLessThanOrEqual(textStart);
}

export async function expectNoHorizontalOverflow(page: Page) {
  const root = await page.evaluate(() => ({ content: document.documentElement.scrollWidth, viewport: document.documentElement.clientWidth }));
  expect(root.content, 'document must not overflow horizontally').toBeLessThanOrEqual(root.viewport);
}
