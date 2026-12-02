import { expect, test } from '@playwright/test';
import { expectSearchIconClear, expectUnobstructed } from './layout';

test('detector fixture accepts clear controls and rejects overlap, clipping and icon intrusion', async ({ page }) => {
  await page.setContent(`
    <div id="container" style="position:relative;width:250px;overflow:hidden">
      <button style="width:120px;height:40px">Run task</button>
      <div id="cover" style="position:absolute;inset:0 auto auto 85px;width:45px;height:40px;background:black;display:none"></div>
    </div>
    <div style="position:relative;margin-top:16px">
      <input aria-label="Filter tasks" style="padding-left:32px">
      <svg id="icon" style="position:absolute;left:8px;top:4px;width:12px;height:12px"><rect width="12" height="12" /></svg>
    </div>`);
  const button = page.getByRole('button', { name: 'Run task' });
  const input = page.getByRole('textbox', { name: 'Filter tasks' });
  const icon = page.locator('#icon');
  await expectUnobstructed(button);
  await expectSearchIconClear(input, icon);
  await page.locator('#cover').evaluate(el => { el.style.display = 'block'; });
  await expect(expectUnobstructed(button)).rejects.toThrow(/covered by div#cover/);
  await page.locator('#cover').evaluate(el => { el.style.display = 'none'; });
  await page.locator('#container').evaluate(el => { el.style.width = '90px'; });
  await expect(expectUnobstructed(button)).rejects.toThrow(/clipped by div/);
  await input.evaluate(el => { el.style.paddingLeft = '8px'; });
  await expect(expectSearchIconClear(input, icon)).rejects.toThrow(/before the input text starts/);
});


test('detector fixture rejects small painted overlays with or without pointer events and accepts transparent or rear layers', async ({ page }) => {
  await page.setContent(`
    <div style="position:relative; isolation:isolate">
      <button style="width:120px;height:40px">Run task</button>
      <div id="overlay" style="position:absolute;left:30px;top:5px;width:12px;height:10px;pointer-events:none;background:black"></div>
    </div>`);
  const button = page.getByRole('button', { name: 'Run task' });
  const overlay = page.locator('#overlay');
  await expect(expectUnobstructed(button)).rejects.toThrow(/covered by div#overlay/);
  await overlay.evaluate(el => { el.style.pointerEvents = 'auto'; });
  await expect(expectUnobstructed(button)).rejects.toThrow(/covered by div#overlay/);
  await overlay.evaluate(el => { el.style.pointerEvents = 'none'; });
  await overlay.evaluate(el => { el.style.opacity = '0'; });
  await expectUnobstructed(button);
  await overlay.evaluate(el => { el.style.opacity = '1'; el.style.background = 'transparent'; });
  await expectUnobstructed(button);
  await overlay.evaluate(el => { el.style.background = 'black'; el.style.zIndex = '-1'; });
  await expectUnobstructed(button);
});


test('detector fixture rejects a click-through SVG fill over button text', async ({ page }) => {
  await page.setContent(`
    <div style="position:relative;isolation:isolate">
      <button style="width:120px;height:40px">Run task</button>
      <svg width="12" height="10" style="position:absolute;left:36px;top:15px;pointer-events:none">
        <rect id="filled-overlay" width="12" height="10" fill="black" />
      </svg>
    </div>`);
  const button = page.getByRole('button', { name: 'Run task' });
  const shape = page.locator('#filled-overlay');
  await expect(expectUnobstructed(button)).rejects.toThrow(/covered by rect#filled-overlay/);
  await shape.evaluate(el => el.setAttribute('fill', 'none'));
  await expectUnobstructed(button);
});

test('detector fixture rejects a click-through SVG stroke over button text', async ({ page }) => {
  await page.setContent(`
    <div style="position:relative;isolation:isolate">
      <button style="width:120px;height:40px">Run task</button>
      <svg width="22" height="12" style="position:absolute;left:35px;top:14px;pointer-events:none">
        <line id="stroke-overlay" x1="2" y1="6" x2="20" y2="6" stroke="black" stroke-width="3" />
      </svg>
    </div>`);
  const button = page.getByRole('button', { name: 'Run task' });
  const shape = page.locator('#stroke-overlay');
  await expect(expectUnobstructed(button)).rejects.toThrow(/covered by line#stroke-overlay/);
  await shape.evaluate(el => el.setAttribute('stroke-opacity', '0'));
  await expectUnobstructed(button);
});
