// Play items in the real Jellyfin Web (served by the server under test)
// and check that playback runs: the clock advances, audio is decoded, a
// seek lands and keeps playing, no media error. With UA set to a Firefox
// user agent, Web picks its Firefox profile (Chromium still decodes).
//
// usage: UA="Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0" \
//          node webcheck.js http://127.0.0.1:8217 <item id> [<item id> ...]
const { chromium } = require('playwright');
const [base, ...ids] = process.argv.slice(2);
const sleep = ms => new Promise(r => setTimeout(r, ms));

const state = page => page.evaluate(() => {
  const v = document.querySelector('video,audio');
  if (!v) return null;
  return {
    kind: v.tagName.toLowerCase(), t: +v.currentTime.toFixed(2), paused: v.paused,
    err: v.error && v.error.code, ready: v.readyState,
    audioBytes: v.webkitAudioDecodedByteCount, videoBytes: v.webkitVideoDecodedByteCount,
    src: v.currentSrc.replace(/api_key=[^&]+/i, 'K').slice(-90),
  };
});

(async () => {
  const browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] });
  const ctx = await browser.newContext(process.env.UA ? { userAgent: process.env.UA } : {});
  const page = await ctx.newPage();
  let urls = [];
  if (process.env.DEBUG) {
    page.on('console', m => { if (/error|warn|hls|media/i.test(m.type() + m.text())) console.log('console', m.type(), m.text().slice(0, 300)); });
    page.on('response', r => { if (r.url().startsWith(base) && r.status() >= 400) console.log('HTTP', r.status(), r.url().replace(base, '').split('?')[0]); });
  }
  page.on('request', r => {
    const u = r.url();
    if (u.startsWith(base) && /stream|master|main\.m3u8|universal|hls1/i.test(u)) urls.push(u.replace(base, '').split('?')[0]);
  });
  await page.goto(base + '/web/'); await sleep(4000);
  if (await page.locator('.btnManual').isVisible().catch(() => false)) await page.locator('.btnManual').click();
  await page.fill('#txtManualName', 'admin'); await page.fill('#txtManualPassword', 'pw');
  await page.locator('.manualLoginForm button[type=submit]').click();
  await page.waitForURL(/home/, { timeout: 15000 }); await sleep(2000);
  for (const id of ids) {
    urls = [];
    await page.goto(base + '/web/#/details?id=' + id); await sleep(3000);
    const name = await page.locator('.itemName, h1, h3').first().textContent().catch(() => id);
    await page.locator('.mainDetailButtons .btnPlay, .btnPlay').locator('visible=true').first().click();
    await sleep(8000);
    const a = await state(page);
    await page.evaluate(() => { const v = document.querySelector('video,audio'); if (v) v.currentTime = Math.min(20, v.duration * 0.6); });
    await sleep(6000);
    const b = await state(page);
    const ok = a && b && !a.err && !b.err && a.t > 1 && b.t > Math.min(20, 0.5) && b.t > a.t && (a.audioBytes || 0) > 0;
    console.log(JSON.stringify({ name: (name || '').trim(), ok, start: a, afterSeek: b, urls: [...new Set(urls)].slice(0, 4) }));
    await page.evaluate(() => { const v = document.querySelector('video,audio'); if (v) v.pause(); });
    await page.keyboard.press('Escape').catch(() => {});
    await page.goto(base + '/web/#/home'); await sleep(2000);
  }
  await browser.close();
})();
