// Pick each version of an item in the real Jellyfin Web's "Version" menu
// (details page), press play, and report what the page asked for and
// what played: the menu's options, the MediaSourceId sent with
// PlaybackInfo, the stream URL and the video's width.
//
// usage: [UA=...] node versioncheck.js http://127.0.0.1:8217 <item id> [<item id> ...]
const { chromium } = require('playwright');
const [base, ...ids] = process.argv.slice(2);
const sleep = ms => new Promise(r => setTimeout(r, ms));

(async () => {
  const browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] });
  const ctx = await browser.newContext(process.env.UA ? { userAgent: process.env.UA } : {});
  const page = await ctx.newPage();
  let asked = [];
  page.on('request', r => {
    const u = r.url();
    if (!u.startsWith(base)) return;
    const path = u.replace(base, '');
    if (/playbackinfo/i.test(path)) {
      const q = new URL(u).searchParams.get('MediaSourceId') || new URL(u).searchParams.get('mediaSourceId');
      let body = {}; try { body = JSON.parse(r.postData() || '{}'); } catch (e) {}
      asked.push({ playbackInfo: path.split('?')[0], mediaSourceId: body.MediaSourceId || q || null });
    } else if (/stream|master\.m3u8/i.test(path)) {
      asked.push({ stream: path.split('?')[0], mediaSourceId: new URL(u).searchParams.get('MediaSourceId') || new URL(u).searchParams.get('mediaSourceId') });
    }
  });
  await page.goto(base + '/web/'); await sleep(4000);
  if (await page.locator('.btnManual').isVisible().catch(() => false)) await page.locator('.btnManual').click();
  await page.fill('#txtManualName', 'admin'); await page.fill('#txtManualPassword', 'pw');
  await page.locator('.manualLoginForm button[type=submit]').click();
  await page.waitForURL(/home/, { timeout: 15000 }); await sleep(2000);
  for (const id of ids) {
    await page.goto(base + '/web/#/details?id=' + id); await sleep(3000);
    const sel = page.locator('select.selectSource').first();
    const visible = await sel.isVisible().catch(() => false);
    const options = visible ? await sel.locator('option').evaluateAll(os => os.map(o => ({ id: o.value, name: o.textContent }))) : [];
    console.log(JSON.stringify({ item: id, menu: visible, options }));
    for (const opt of (options.length ? options : [{ id: null }])) {
      await page.goto(base + '/web/#/details?id=' + id); await sleep(3000);
      if (opt.id) { await sel.selectOption(opt.id); await sleep(1000); }
      asked = [];
      await page.locator('.mainDetailButtons .btnPlay, .btnPlay').locator('visible=true').first().click();
      await sleep(6000);
      const v = await page.evaluate(() => { const v = document.querySelector('video'); return v && { w: v.videoWidth, h: v.videoHeight, t: +v.currentTime.toFixed(1), err: v.error && v.error.code }; });
      console.log(JSON.stringify({ picked: opt.name || null, pickedId: opt.id, played: v, asked: asked.slice(0, 4) }));
      await page.keyboard.press('Escape').catch(() => {});
      await page.goto(base + '/web/#/home'); await sleep(1500);
    }
  }
  await browser.close();
})();
