// Capture the DeviceProfile Jellyfin Web sends from this browser (headless
// Chromium), for a video and for a track. usage:
//   node capture_web.js <baseUrl> <videoItemId> <audioItemId> <out.json>
// UA=<user agent> makes Jellyfin Web take its branches for that browser
// (codec answers still come from Chromium); used for Firefox, which can't
// be downloaded here.
const { chromium } = require('playwright');
const fs = require('fs');
const [base, videoId, audioId, out] = process.argv.slice(2);
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const browser = await chromium.launch();
  const page = await (await browser.newContext({ viewport: { width: 1400, height: 900 }, ...(process.env.UA ? { userAgent: process.env.UA } : {}) })).newPage();
  const bodies = [];
  page.on('request', r => {
    if (/PlaybackInfo/i.test(r.url()) && r.method() === 'POST') bodies.push({ url: r.url().replace(base, ''), body: JSON.parse(r.postData() || '{}') });
  });
  await page.goto(base + '/web/'); await sleep(4000);
  if (await page.locator('.btnManual').isVisible().catch(() => false)) await page.locator('.btnManual').click();
  await page.fill('#txtManualName', 'admin'); await page.fill('#txtManualPassword', 'pw');
  await page.locator('.manualLoginForm button[type=submit]').click();
  await page.waitForURL(/home/, { timeout: 15000 }); await sleep(3000);
  for (const id of [videoId, audioId]) {
    await page.goto(base + '/web/#/details?id=' + id); await sleep(3000);
    await page.locator('.mainDetailButtons .btnPlay, .btnPlay').locator('visible=true').first().click();
    await sleep(6000);
    await page.goto(base + '/web/#/home'); await sleep(2000);
  }
  fs.writeFileSync(out, JSON.stringify(bodies, null, 1));
  console.log(bodies.map(b => b.url).join('\n'));
  await browser.close();
})();
