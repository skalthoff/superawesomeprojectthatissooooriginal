// Drive Jellyfin Web through every screen and record what it asks the server.
// usage: node crawl.js <baseUrl> <outfile> [onlyStep]
const { chromium } = require('playwright');
const fs = require('fs');
const [base, out, only] = process.argv.slice(2);
const HEX = /[0-9a-f]{32}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi;
const log = { base, steps: [] };
let pageRef = null, cur = null, names = {}, token = null, userId = null;
const sleep = ms => new Promise(r => setTimeout(r, ms));

function norm(u) {
  const url = new URL(u);
  const sub = s => s.replace(HEX, m => names[m.replace(/-/g, '').toLowerCase()] || '<id>');
  const q = [...url.searchParams.keys()].filter(k => !/^(api_key|ApiKey|_|PlaySessionId|DeviceId|MediaSourceId|Tag|tag|StartTimeTicks|runtimeTicks|actualSegmentLengthTicks)$/i.test(k)).sort();
  return { path: sub(url.pathname), query: q.map(k => k + '=' + sub(url.searchParams.get(k)).slice(0, 80)).join('&') };
}
function shape(v, depth = 0) {
  if (Array.isArray(v)) return v.length ? [shape(v[0], depth + 1)] : [];
  if (v && typeof v === 'object') { if (depth > 2) return '{}'; const o = {}; for (const k of Object.keys(v).sort()) o[k] = shape(v[k], depth + 1); return o; }
  return v === null ? 'null' : typeof v;
}
async function api(path) {
  const r = await fetch(base + path, { headers: { Authorization: `MediaBrowser Client="audit", Device="audit", DeviceId="audit-api", Version="1", Token="${token}"` } });
  return r.json();
}
async function step(name, fn) {
  if (only && name !== 'login' && !new RegExp(only).test(name)) return;
  cur = { name, requests: [], console: [], errors: [], notes: [] };
  log.steps.push(cur);
  try { await fn(); } catch (e) { cur.errors.push('STEP FAILED: ' + e.message.split('\n')[0]); await pageRef.screenshot({ path: `${out}.fail.${name.replace(/\//g,'_')}.png` }).catch(() => { }); }
  await sleep(1500);
  process.stdout.write(`${name}: ${cur.requests.length} req, ${cur.requests.filter(r => r.status >= 400).length} bad, ${cur.console.length + cur.errors.length} errs\n`);
}

(async () => {
  const browser = await chromium.launch();
  const ctx = await browser.newContext({ viewport: { width: 1400, height: 900 } });
  const page = await ctx.newPage(); pageRef = page;
  page.on('console', m => { if (cur && (m.type() === 'error' || m.type() === 'warning')) cur.console.push(m.type() + ': ' + m.text().slice(0, 300)); });
  page.on('pageerror', e => cur && cur.errors.push('pageerror: ' + e.message.slice(0, 300)));
  page.on('response', async resp => {
    const req = resp.request(); const u = resp.url();
    if (!cur || !u.startsWith(base) || u.includes('/web/')) return;
    const n = norm(u); const e = { method: req.method(), ...n, status: resp.status() };
    const ct = resp.headers()['content-type'] || ''; e.ct = ct.split(';')[0];
    if (ct.includes('json')) { try { const j = await resp.json(); e.shape = shape(j); if (j && j.Items) e.count = j.Items.length; } catch { } }
    const pd = req.postData(); if (pd && pd.length < 4000) { try { e.body = shape(JSON.parse(pd)); } catch { } }
    cur.requests.push(e);
  });
  page.on('requestfailed', r => { if (cur && r.url().startsWith(base) && !r.url().includes('/web/')) cur.requests.push({ method: r.method(), ...norm(r.url()), status: 'FAILED ' + (r.failure() || {}).errorText }); });
  page.on('websocket', ws => { ws.on('framereceived', f => { if (cur && typeof f.payload === 'string') { try { const j = JSON.parse(f.payload); cur.requests.push({ method: 'WS<', path: j.MessageType, status: 0 }); } catch { } } }); ws.on('framesent', f => { if (cur && typeof f.payload === 'string') { try { const j = JSON.parse(f.payload); cur.requests.push({ method: 'WS>', path: j.MessageType, status: 0 }); } catch { } } }); });

  const go = async (hash, wait = 2500) => { await page.goto(base + '/web/#' + hash); await page.waitForLoadState('networkidle', { timeout: 8000 }).catch(() => { }); await sleep(wait); };
  const click = async (sel, opts = {}) => { const l = page.locator(sel).locator('visible=true').first(); await l.waitFor({ state: 'visible', timeout: opts.timeout || 6000 }); await l.click(); await sleep(opts.wait || 1200); };
  const shot = async n => page.screenshot({ path: `${out}.${n}.png` }).catch(() => { });
  const pick = async (sel, text) => { await page.locator(sel).filter({ hasText: text }).locator('visible=true').first().click({ timeout: 6000 }); await sleep(1200); };
  const playerTime = () => page.evaluate(() => { const v = document.querySelector('video, audio'); return v ? { t: v.currentTime, paused: v.paused, src: (v.currentSrc || '').replace(/api_key=[^&]+/, ''), err: v.error && v.error.code, ready: v.readyState } : null; });

  await step('login', async () => {
    await page.goto(base + '/web/'); await sleep(4000);
    if (await page.locator('.btnManual, #txtManualName').count() === 0) cur.notes.push('no login form found');
    if (await page.locator('.btnManual').isVisible().catch(() => false)) await click('.btnManual');
    await page.fill('#txtManualName', 'admin'); await page.fill('#txtManualPassword', 'pw');
    await page.locator('.manualLoginForm button[type=submit]').click();
    await page.waitForURL(/home/, { timeout: 15000 }); await sleep(4000);
    const creds = JSON.parse(await page.evaluate(() => localStorage.getItem('jellyfin_credentials')));
    token = creds.Servers[0].AccessToken; userId = creds.Servers[0].UserId;
  });
  // name map for normalisation
  names[userId] = 'USER';
  const all = await api(`/Users/${userId}/Items?Recursive=true&Fields=Path&IncludeItemTypes=Movie,Series,Season,Episode,MusicAlbum,Audio,BoxSet,Playlist,Folder,CollectionFolder`);
  const views = await api(`/UserViews?userId=${userId}`);
  for (const i of [...all.Items, ...views.Items]) names[i.Id] = `${i.Type}:${i.Name}`;
  const byName = (t, n) => all.Items.find(i => i.Type === t && (!n || i.Name.startsWith(n)));
  const view = n => views.Items.find(v => v.Name === n);
  for (const t of ['Artists/AlbumArtists', 'Artists', 'Genres', 'MusicGenres', 'Persons', 'Studios']) {
    try { const r = await api(`/${t}?userId=${userId}&Recursive=true`); for (const i of r.Items) names[i.Id] = `${i.Type}:${i.Name}`; } catch { }
  }
  const movie = byName('Movie', 'Night Watch'), hevc = byName('Movie', 'Hevc Feature'), series = byName('Series', 'Test Show');
  const season = all.Items.find(i => i.Type === 'Season' && i.SeriesName === 'Test Show');
  const ep = all.Items.find(i => i.Type === 'Episode' && i.SeriesName === 'Test Show');
  const album = byName('MusicAlbum', 'Test Album');
  const mv = view('Movies'), tv = view('Shows'), mu = view('Music');
  const artist = Object.entries(names).find(([k, v]) => v === 'MusicArtist:Test Artist');
  const person = Object.entries(names).find(([k, v]) => v.startsWith('Person:'));
  const genre = Object.entries(names).find(([k, v]) => v === 'Genre:Drama');
  log.ids = { movie: movie && movie.Id, series: series && series.Id, album: album && album.Id };

  await step('home', () => go('/home', 4000));
  await step('home-favorites-tab', async () => { await go('/home?tab=1', 3000); });
  await step('movies-tab-movies', () => go(`/movies?topParentId=${mv.Id}&collectionType=movies&tab=0`));
  await step('movies-tab-suggestions', () => go(`/movies?topParentId=${mv.Id}&collectionType=movies&tab=1`));
  await step('movies-tab-favorites', () => go(`/movies?topParentId=${mv.Id}&collectionType=movies&tab=2`));
  await step('movies-tab-collections', () => go(`/movies?topParentId=${mv.Id}&collectionType=movies&tab=3`));
  await step('movies-tab-genres', () => go(`/movies?topParentId=${mv.Id}&collectionType=movies&tab=4`));
  await step('movies-sort-filter', async () => {
    await go(`/movies?topParentId=${mv.Id}&collectionType=movies&tab=0`);
    await click('.btnSort'); await pick('.actionSheetMenuItem, label', 'Date added'); await page.keyboard.press('Escape'); await sleep(1500);
    await click('.btnFilter'); await sleep(1500); await page.keyboard.press('Escape');
  });
  await step('tv-tab-shows', () => go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=0`));
  await step('tv-tab-suggestions', () => go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=1`));
  await step('tv-tab-upcoming', () => go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=2`));
  await step('tv-tab-genres', () => go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=3`));
  await step('tv-tab-networks', () => go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=4`));
  await step('tv-tab-episodes', () => go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=5`));
  for (let t = 0; t <= 6; t++) await step(`music-tab-${t}`, () => go(`/music?topParentId=${mu.Id}&collectionType=music&tab=${t}`));
  await step('details-movie', () => go(`/details?id=${movie.Id}&serverId=`, 3500));
  await step('details-hevc', () => go(`/details?id=${hevc.Id}`, 3000));
  await step('details-series', () => go(`/details?id=${series.Id}`, 3500));
  await step('details-season', () => go(`/details?id=${season.Id}`, 3000));
  await step('details-episode', () => go(`/details?id=${ep.Id}`, 3000));
  await step('details-album', () => go(`/details?id=${album.Id}`, 3000));
  if (artist) await step('details-artist', () => go(`/details?id=${artist[0]}`, 3000));
  if (person) await step('details-person', () => go(`/details?id=${person[0]}`, 3000));
  if (genre) await step('details-genre', () => go(`/list?genreId=${genre[0]}&parentId=${mv.Id}&serverId=`, 3000));
  await step('search', async () => { await go('/search'); await page.fill('#searchTextInput, input[type=search]', 'test'); await sleep(3500); });
  await step('search-song', async () => { await go('/search'); await page.fill('#searchTextInput, input[type=search]', 'song'); await sleep(3500); });

  await step('favorite-movie', async () => { await go(`/details?id=${movie.Id}`); await click('.mainDetailButtons .btnUserRating, .btnUserRating'); });
  await step('mark-played-movie', async () => { await go(`/details?id=${movie.Id}`); await click('.mainDetailButtons .btnPlaystate, .btnPlaystate'); await click('.mainDetailButtons .btnPlaystate, .btnPlaystate'); });
  await step('favorite-check', () => go(`/home?tab=1`, 3000));

  await step('play-movie', async () => {
    await go(`/details?id=${movie.Id}`); await click('.mainDetailButtons .btnPlay, .btnPlay', { wait: 8000 });
    const a = await playerTime(); await sleep(4000); const b = await playerTime(); cur.notes.push('player ' + JSON.stringify(a) + ' -> ' + JSON.stringify(b));
    if (!b || b.t <= (a ? a.t : 0)) cur.errors.push('VIDEO NOT ADVANCING');
    await shot('play-movie');
  });
  await step('movie-quality', async () => {
    await page.mouse.move(700, 400); await sleep(400); await click('.btnVideoOsdSettings'); await pick('.actionSheetMenuItem', 'Quality'); await pick('.actionSheetMenuItem', '3 Mbps'); await sleep(9000);
    const b = await playerTime(); cur.notes.push('after quality ' + JSON.stringify(b)); if (!b || !b.src) cur.errors.push('NO SOURCE AFTER QUALITY');
    await shot('quality');
  });
  await step('movie-seek', async () => {
    await page.mouse.move(700, 450); await sleep(500);
    await page.evaluate(() => { const v = document.querySelector('video'); v && (v.currentTime = 70); });
    await sleep(5000); const b = await playerTime(); cur.notes.push('after seek ' + JSON.stringify(b)); if (!b || b.t < 70) cur.errors.push('SEEK FAILED');
  });
  await step('movie-seek-osd', async () => {
    // seek through the OSD slider like a user
    await page.mouse.move(700, 450); await sleep(500);
    const s = page.locator('.osdPositionSlider').first(); const box = await s.boundingBox();
    if (box) { await page.mouse.click(box.x + box.width * 0.25, box.y + box.height / 2); await sleep(6000); }
    const b = await playerTime(); cur.notes.push('after osd seek ' + JSON.stringify(b));
  });
  await step('movie-audio-switch', async () => {
    await page.mouse.move(700, 400); await sleep(400); await click('.btnAudio'); await pick('.actionSheetMenuItem', 'French'); await sleep(7000);
    const b = await playerTime(); cur.notes.push('after audio switch ' + JSON.stringify(b)); await shot('audio');
  });
  await step('movie-subtitle-switch', async () => {
    await page.mouse.move(700, 400); await sleep(400); await click('.btnSubtitles'); await pick('.actionSheetMenuItem', 'English'); await sleep(5000);
    cur.notes.push('cues ' + await page.evaluate(() => { const v = document.querySelector('video'); return v ? [...v.textTracks].map(t => t.mode + ':' + (t.cues ? t.cues.length : -1)).join(',') : 'none'; }));
    cur.notes.push('overlay ' + await page.locator('.videoSubtitles').count());
    await shot('subs');
  });
  await step('movie-external-sub', async () => {
    await page.mouse.move(700, 400); await sleep(400); await click('.btnSubtitles'); await pick('.actionSheetMenuItem', 'Spanish'); await sleep(5000);
    cur.notes.push('cues ' + await page.evaluate(() => { const v = document.querySelector('video'); return v ? [...v.textTracks].map(t => t.mode + ':' + (t.cues ? t.cues.length : -1)).join(',') : 'none'; }));
  });
  await step('movie-playback-info-menu', async () => {
    await page.mouse.move(700, 400); await sleep(400); await click('.btnVideoOsdSettings'); await pick('.actionSheetMenuItem', 'Playback Info'); await sleep(3000); await shot('stats');
    cur.notes.push((await page.locator('.playerStats').innerText().catch(() => 'no stats')).slice(0, 600));
  });
  await step('movie-stop', async () => { await page.keyboard.press('Escape'); await page.goBack(); await sleep(4000); });
  await step('resume-row', async () => { await go('/home', 4000); cur.notes.push('resume cards ' + await page.locator('.section0 .card, [data-section=resume] .card').count()); });

  await step('play-hevc-transcode', async () => {
    await go(`/details?id=${hevc.Id}`); await click('.mainDetailButtons .btnPlay, .btnPlay', { wait: 12000 });
    const a = await playerTime(); await sleep(5000); const b = await playerTime(); cur.notes.push('player ' + JSON.stringify(a) + ' -> ' + JSON.stringify(b));
    if (!b || b.t <= (a ? a.t : 0)) cur.errors.push('VIDEO NOT ADVANCING');
    await shot('hevc');
  });
  await step('hevc-seek', async () => {
    await page.evaluate(() => { const v = document.querySelector('video'); v && (v.currentTime = 80); }); await sleep(8000);
    const b = await playerTime(); cur.notes.push('after seek ' + JSON.stringify(b)); if (!b || b.t < 80) cur.errors.push('SEEK FAILED');
  });
  await step('hevc-stop', async () => { await page.goBack(); await sleep(4000); });

  await step('play-episode-nextup', async () => {
    await go(`/details?id=${ep.Id}`); await click('.mainDetailButtons .btnPlay, .btnPlay', { wait: 8000 });
    await page.evaluate(() => { const v = document.querySelector('video'); v && (v.currentTime = v.duration - 3); }); await sleep(15000);
    cur.notes.push('after end ' + JSON.stringify(await playerTime()) + ' url ' + page.url().replace(base, ''));
    await shot('nextep');
    await page.goBack(); await sleep(3000);
  });
  await step('nextup-row', async () => { await go(`/tv?topParentId=${tv.Id}&collectionType=tvshows&tab=1`, 3000); cur.notes.push('cards ' + await page.locator('.card').count()); });

  await step('play-album', async () => {
    await go(`/details?id=${album.Id}`); await click('.mainDetailButtons .btnPlay, .btnPlay', { wait: 6000 });
    const a = await playerTime(); await sleep(3000); const b = await playerTime(); cur.notes.push('audio ' + JSON.stringify(a) + ' -> ' + JSON.stringify(b));
    if (!b || b.t <= (a ? a.t : 0)) cur.errors.push('AUDIO NOT ADVANCING');
    await shot('nowplaying');
  });
  await step('audio-next', async () => { await click('.nowPlayingBar .nextTrackButton, .btnNextTrack'); await sleep(4000); cur.notes.push(await page.locator('.nowPlayingBarText').innerText().catch(() => '')); });
  await step('audio-seek', async () => { await page.evaluate(() => { const v = document.querySelector('audio'); v && (v.currentTime = 30); }); await sleep(3000); cur.notes.push(JSON.stringify(await playerTime())); });
  await step('queue', async () => { await go('/queue', 3000); });
  await step('lyrics', async () => { await go('/lyrics', 3000); cur.notes.push((await page.locator('.lyricsContainer, .lyricWrapper').first().innerText().catch(() => 'none')).slice(0, 200)); });
  await step('audio-stop', async () => { await page.locator('.nowPlayingBar .stopButton, .btnStop').first().click().catch(() => { }); await sleep(3000); });
  await step('instant-mix', async () => {
    await go(`/details?id=${album.Id}`); await click('.mainDetailButtons .btnMoreCommands, .btnMoreCommands'); await pick('.actionSheetMenuItem', 'Instant Mix'); await sleep(5000);
    await page.locator('.nowPlayingBar .stopButton').first().click().catch(() => { });
  });

  await step('add-to-playlist', async () => {
    await go(`/details?id=${album.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Add to playlist');
    await sleep(1500); await page.locator('#selectPlaylistToAddTo').selectOption({ index: 0 }).catch(() => { });
    await page.fill('#txtNewPlaylistName', 'Audit Playlist').catch(e => cur.notes.push('no name field')); await click('.dialog button[type=submit]', { wait: 3000 });
  });
  await step('playlist-view', async () => {
    const pl = (await api(`/Items?userId=${userId}&IncludeItemTypes=Playlist&Recursive=true`)).Items[0];
    if (!pl) { cur.errors.push('NO PLAYLIST CREATED'); return; } names[pl.Id] = 'Playlist:' + pl.Name; await go(`/details?id=${pl.Id}`, 3000);
    cur.notes.push('rows ' + await page.locator('.listItem').count());
  });
  await step('add-to-collection', async () => {
    await go(`/details?id=${movie.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Add to collection');
    await sleep(1500); await page.fill('#txtNewCollectionName', 'Audit Collection').catch(() => cur.notes.push('no name field')); await click('.dialog button[type=submit]', { wait: 4000 });
  });
  await step('collection-view', async () => {
    const c = (await api(`/Items?userId=${userId}&IncludeItemTypes=BoxSet&Recursive=true`)).Items[0];
    if (!c) { cur.errors.push('NO COLLECTION CREATED'); return; } names[c.Id] = 'BoxSet:' + c.Name; await go(`/details?id=${c.Id}`, 3000);
    cur.notes.push('cards ' + await page.locator('.card').count());
  });
  await step('edit-metadata', async () => {
    await go(`/details?id=${movie.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Edit metadata'); await sleep(3000);
    await page.fill('#txtOverview', 'Edited overview').catch(() => cur.notes.push('no overview field')); await click('.metadataEditorForm button[type=submit], .btnSave', { wait: 3000 }).catch(e => cur.errors.push('save: ' + e.message.split('\n')[0]));
    await page.keyboard.press('Escape');
  });
  await step('edit-images', async () => { await go(`/details?id=${movie.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Edit images'); await sleep(3000); await page.keyboard.press('Escape'); });
  await step('identify', async () => { await go(`/details?id=${movie.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Identify'); await sleep(3000); await page.keyboard.press('Escape'); });
  await step('refresh-metadata', async () => { await go(`/details?id=${movie.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Refresh metadata'); await sleep(1500); await click('.dialog button[type=submit]', { wait: 3000 }); });
  await step('download-info', async () => { await go(`/details?id=${movie.Id}`); await click('.btnMoreCommands'); await pick('.actionSheetMenuItem', 'Media info'); await sleep(2500); await page.keyboard.press('Escape'); });

  for (const p of ['mypreferencesmenu', 'mypreferencesdisplay', 'mypreferenceshome', 'mypreferencesplayback', 'mypreferencessubtitles', 'mypreferencescontrols', 'mypreferencesquickconnect', `userprofile?userId=${userId}`])
    await step('prefs-' + p.split('?')[0], () => go('/' + p, 3000));
  await step('prefs-save-display', async () => { await go('/mypreferencesdisplay', 3000); await click('.btnSave, button[type=submit]', { wait: 2500 }); });
  await step('prefs-save-home', async () => { await go('/mypreferenceshome', 3000); await click('.btnSave, button[type=submit]', { wait: 2500 }); });
  await step('prefs-save-playback', async () => { await go('/mypreferencesplayback', 3000); await click('.btnSave, button[type=submit]', { wait: 2500 }); });

  const dash = ['dashboard', 'dashboard/settings', 'dashboard/branding', 'dashboard/users', `dashboard/users/profile?userId=${userId}`, `dashboard/users/access?userId=${userId}`, `dashboard/users/parentalcontrol?userId=${userId}`, `dashboard/users/password?userId=${userId}`, 'dashboard/users/add',
    'dashboard/libraries', 'dashboard/libraries/display', 'dashboard/libraries/metadata', 'dashboard/libraries/nfo', 'dashboard/playback/transcoding', 'dashboard/playback/resume', 'dashboard/playback/streaming', 'dashboard/playback/trickplay',
    'dashboard/devices', 'dashboard/activity', 'dashboard/networking', 'dashboard/keys', 'dashboard/logs', 'dashboard/tasks', 'dashboard/plugins', 'dashboard/plugins/catalog', 'dashboard/plugins/repositories', 'dashboard/livetv', 'dashboard/backups', 'dashboard/settings/branding'];
  for (const d of dash) await step('dash-' + d.split('?')[0], () => go('/' + d, 3000));
  await step('dash-task-run', async () => { await go('/dashboard/tasks', 3000); const t = page.locator('a[href*="tasks/"], .listItem').first(); await t.click().catch(() => cur.notes.push('no task link')); await sleep(3000); });
  await step('dash-library-edit', async () => { await go('/dashboard/libraries', 3000); await page.locator('.card').first().click().catch(() => { }); await sleep(1500); await pick('.actionSheetMenuItem', 'Manage library').catch(() => cur.notes.push('no manage')); await sleep(3000); await page.keyboard.press('Escape'); });
  await step('dash-scan-all', async () => { await go('/dashboard/libraries', 3000); await click('#btnRefresh, .btnRefresh, button:has-text("Scan All Libraries")', { wait: 5000 }).catch(e => cur.notes.push('no scan btn')); });
  await step('dash-save-general', async () => { await go('/dashboard/settings', 3000); await click('button[type=submit]', { wait: 3000 }); });
  await step('dash-save-transcoding', async () => { await go('/dashboard/playback/transcoding', 3000); await click('button[type=submit]', { wait: 3000 }); });
  await step('dash-add-user', async () => { await go('/dashboard/users/add', 3000); await page.fill('#txtUsername', 'kid'); await page.fill('#txtPassword', 'kidpw').catch(() => { }); await click('button[type=submit]', { wait: 4000 }); });
  await step('dash-users-after', () => go('/dashboard/users', 3000));
  await step('quickconnect', () => go('/quickconnect', 3000));

  await step('resume-movie', async () => {
    await go(`/details?id=${movie.Id}`); await click('.mainDetailButtons .btnResume, .btnResume', { wait: 8000 });
    const a = await playerTime(); cur.notes.push('resumed at ' + (a ? Math.round(a.t) : 'none')); if (!a || a.t < 20) cur.errors.push('DID NOT RESUME');
    await page.goBack(); await sleep(3000);
  });
  await step('play-series', async () => {
    await go(`/details?id=${series.Id}`); await click('.mainDetailButtons .btnPlay', { wait: 8000 });
    cur.notes.push('playing ' + await page.locator('.osdTitle, .pageTitle').first().innerText().catch(() => '?'));
    const a = await playerTime(); if (!a || a.t <= 0) cur.errors.push('SERIES PLAY FAILED');
    await page.goBack(); await sleep(3000);
  });
  await step('shuffle-series', async () => {
    await go(`/details?id=${series.Id}`); await click('.mainDetailButtons .btnShuffle', { wait: 8000 });
    const a = await playerTime(); if (!a || a.t <= 0) cur.errors.push('SHUFFLE FAILED'); await page.goBack(); await sleep(3000);
  });
  await step('season-mark-played', async () => { await go(`/details?id=${season.Id}`); await click('.mainDetailButtons .btnPlaystate'); await sleep(2000); cur.notes.push('played icons ' + await page.locator('.playedIndicator').count()); });
  await step('shuffle-album', async () => {
    await go(`/details?id=${album.Id}`); await click('.mainDetailButtons .btnShuffle', { wait: 6000 });
    const a = await playerTime(); if (!a || a.t <= 0) cur.errors.push('SHUFFLE FAILED'); await page.locator('.nowPlayingBar .stopButton').first().click().catch(() => { });
  });
  await step('artist-play', async () => {
    if (!artist) return; await go(`/details?id=${artist[0]}`); await click('.mainDetailButtons .btnPlay', { wait: 6000 });
    const a = await playerTime(); if (!a || a.t <= 0) cur.errors.push('ARTIST PLAY FAILED'); await page.locator('.nowPlayingBar .stopButton').first().click().catch(() => { });
  });
  await step('genre-music-list', async () => { await go(`/music?topParentId=${mu.Id}&collectionType=music&tab=6`); await page.locator('.card').locator('visible=true').first().click().catch(() => cur.notes.push('no genre card')); await sleep(3000); cur.notes.push('cards ' + await page.locator('.card').locator('visible=true').count()); });
  await step('kid-login', async () => {
    await go('/mypreferencesmenu', 2000); await page.locator('.btnLogout').locator('visible=true').first().click().catch(() => { }); await sleep(3000);
    await page.goto(base + '/web/#/login'); await sleep(3000);
    if (await page.locator('.btnManual').isVisible().catch(() => false)) await click('.btnManual');
    await page.fill('#txtManualName', 'kid'); await page.fill('#txtManualPassword', 'kidpw');
    await page.locator('.manualLoginForm button[type=submit]').locator('visible=true').click(); await sleep(5000);
    cur.notes.push('url ' + page.url().replace(base, '')); await go('/home', 4000); cur.notes.push('views ' + await page.locator('.section0 .card').count());
  });
  await step('logout', async () => { await go('/mypreferencesmenu', 2500); await click('.btnLogout, .lnkSignOut', { wait: 3000 }).catch(() => cur.notes.push('no logout btn')); });

  fs.writeFileSync(out, JSON.stringify(log, null, 1));
  await browser.close();
})();
