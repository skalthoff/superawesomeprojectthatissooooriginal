// Playback Reporting dashboard page: reads /user_usage_stats and draws
// its charts without any library.

const COLORS = ['#00a4dc', '#aa5cc3', '#f2994a', '#27ae60', '#eb5757', '#f2c94c', '#56ccf2', '#bb6bd9', '#6fcf97', '#e0e0e0'];
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function duration(secs) {
    secs = Math.max(0, Math.round(secs || 0));
    const h = Math.floor(secs / 3600);
    const m = Math.floor(secs / 60) % 60;
    if (h >= 48) return `${Math.round(h / 24)}d ${h % 24}h`;
    if (h > 0) return `${h}h ${m}m`;
    return `${m}m`;
}

function localDate(d) {
    const z = new Date(d.getTime() - d.getTimezoneOffset() * 60000);
    return z.toISOString().slice(0, 10);
}

export default function (view) {
    const $ = id => view.querySelector('#' + id);
    const state = { types: null, userColors: {} };

    function params(extra) {
        const p = {
            days: $('prDays').value,
            endDate: $('prEnd').value || localDate(new Date()),
            timezoneOffset: -new Date().getTimezoneOffset() / 60
        };
        const types = selectedTypes();
        if (types !== null) p.filter = types.join(',');
        return Object.assign(p, extra || {});
    }

    function get(path, extra) {
        return ApiClient.getJSON(ApiClient.getUrl('user_usage_stats/' + path, params(extra)));
    }

    function selectedTypes() {
        const boxes = [...view.querySelectorAll('#prTypes input')];
        if (!boxes.length || boxes.every(b => b.checked)) return null;
        return boxes.filter(b => b.checked).map(b => b.value);
    }

    function colorFor(userId) {
        if (!(userId in state.userColors)) {
            state.userColors[userId] = COLORS[Object.keys(state.userColors).length % COLORS.length];
        }
        return state.userColors[userId];
    }

    async function loadTypes() {
        const types = await ApiClient.getJSON(ApiClient.getUrl('user_usage_stats/type_filter_list'));
        $('prTypes').innerHTML = types.map(t =>
            `<label><input type="checkbox" value="${esc(t)}" checked> ${esc(t)}</label>`).join('')
            || '<span class="pr-empty">No plays yet</span>';
        state.types = types;
    }

    function renderTiles(users) {
        const plays = users.reduce((n, u) => n + u.total_count, 0);
        const secs = users.reduce((n, u) => n + u.total_time, 0);
        $('prTiles').innerHTML = [
            [plays.toLocaleString(), 'plays'],
            [duration(secs), 'played'],
            [users.length, users.length === 1 ? 'person watching' : 'people watching']
        ].map(([v, l]) => `<div class="pr-tile"><b>${esc(v)}</b><span>${esc(l)}</span></div>`).join('');
    }

    function renderUsers(users) {
        if (!users.length) {
            $('prUsers').innerHTML = '<tr><td class="pr-empty">Nothing was played in this period.</td></tr>';
            return;
        }
        $('prUsers').innerHTML = '<tr><th>User</th><th>Last played</th><th>Last seen</th><th class="num">Plays</th><th class="num">Time</th></tr>'
            + users.map(u => `<tr>
                <td><i style="display:inline-block;width:.7em;height:.7em;border-radius:50%;margin-right:.45em;background:${colorFor(u.user_id)}"></i>${esc(u.user_name)}</td>
                <td>${esc(u.item_name)}<div style="opacity:.6;font-size:.88em">${esc(u.client_name)}${u.device_name ? ' · ' + esc(u.device_name) : ''}</div></td>
                <td>${esc(u.last_seen.trim())} ago</td>
                <td class="num">${u.total_count}</td>
                <td class="num">${duration(u.total_time)}</td>
            </tr>`).join('');
    }

    function renderDays(rows, byTime) {
        const labels = rows.find(r => r.user_id === 'labels_user');
        const users = rows.filter(r => r.user_id !== 'labels_user');
        const days = Object.keys(labels ? labels.user_usage : {}).sort();
        const totals = days.map(d => users.reduce((n, u) => n + (u.user_usage[d] || 0), 0));
        const max = Math.max(1, ...totals);
        $('prDaysChart').innerHTML = days.map((d, i) => {
            const segs = users.filter(u => u.user_usage[d] > 0).map(u => {
                const v = u.user_usage[d];
                const tip = `${u.user_name}, ${d}: ${byTime ? duration(v) : v + (v === 1 ? ' play' : ' plays')}`;
                return `<div data-user="${esc(u.user_id)}" data-name="${esc(u.user_name)}" data-date="${d}" title="${esc(tip)}" style="height:${(v / max * 100).toFixed(2)}%;background:${colorFor(u.user_id)}"></div>`;
            }).join('');
            return `<div class="pr-day" title="${d}: ${byTime ? duration(totals[i]) : totals[i]}">${segs}</div>`;
        }).join('');
        const first = days[0] || '';
        const last = days[days.length - 1] || '';
        $('prDaysAxis').innerHTML = `<span>${esc(first)}</span><span>peak ${byTime ? duration(max) : max} a day</span><span>${esc(last)}</span>`;
        $('prLegend').innerHTML = users.map(u =>
            `<span><i style="background:${colorFor(u.user_id)}"></i>${esc(u.user_name)}</span>`).join('');
    }

    async function showDay(userId, name, date) {
        const items = await ApiClient.getJSON(ApiClient.getUrl(
            `user_usage_stats/${encodeURIComponent(userId)}/${date}/GetItems`, params()));
        $('prDayDetail').innerHTML = `<h3 style="font-weight:500">${esc(name)} on ${esc(date)}</h3>`
            + (items.length ? '<div class="pr-scroll"><table><tr><th>Time</th><th>Item</th><th>Type</th><th>Client</th><th>Method</th><th class="num">Played</th></tr>'
                + items.map(i => `<tr><td style="white-space:nowrap">${esc(i.Time)}</td><td>${esc(i.Name)}</td><td>${esc(i.Type)}</td>
                    <td>${esc(i.Client)}${i.Device ? '<div style="opacity:.6;font-size:.88em">' + esc(i.Device) + '</div>' : ''}</td>
                    <td>${esc(i.Method)}</td><td class="num">${duration(+i.Duration)}</td></tr>`).join('')
                + '</table></div>'
                : '<p class="pr-empty">Nothing played.</p>');
    }

    function renderHeat(report) {
        const max = Math.max(1, ...Object.values(report));
        let html = '<div></div>' + Array.from({ length: 24 }, (_, h) =>
            `<div class="lbl" style="justify-content:center">${h % 3 === 0 ? h : ''}</div>`).join('');
        // Monday first.
        for (const d of [1, 2, 3, 4, 5, 6, 0]) {
            html += `<div class="lbl">${DAYS[d]}</div>`;
            for (let h = 0; h < 24; h++) {
                const v = report[`${d}-${String(h).padStart(2, '0')}`] || 0;
                const a = v ? 0.12 + 0.88 * v / max : 0.06;
                const bg = v ? `rgba(0,164,220,${a.toFixed(3)})` : 'rgba(127,127,127,.08)';
                html += `<div title="${DAYS[d]} ${h}:00, ${duration(v)}" style="background:${bg}"></div>`;
            }
        }
        $('prHeat').innerHTML = html;
    }

    function bars(title, rows, byTime) {
        const key = byTime ? 'time' : 'count';
        const sorted = rows.filter(r => r[key] > 0).sort((a, b) => b[key] - a[key]).slice(0, 10);
        const max = Math.max(1, ...sorted.map(r => r[key]));
        return `<div class="pr-bars"><h3>${esc(title)}</h3>` + (sorted.length
            ? sorted.map(r => `<div class="pr-bar"><div class="row"><span>${esc(r.label || 'Unknown')}</span><span>${byTime ? duration(r.time) : r.count}</span></div>
                <div class="track"><div class="fill" style="width:${(r[key] / max * 100).toFixed(1)}%"></div></div></div>`).join('')
            : '<p class="pr-empty">Nothing yet.</p>') + '</div>';
    }

    function top(rows, byTime) {
        const key = byTime ? 'time' : 'count';
        const sorted = rows.filter(r => r.label).sort((a, b) => b[key] - a[key] || b.count - a.count).slice(0, 20);
        if (!sorted.length) return '<tr><td class="pr-empty">Nothing played in this period.</td></tr>';
        return '<tr><th>Title</th><th class="num">Plays</th><th class="num">Time</th></tr>'
            + sorted.map(r => `<tr><td>${esc(r.label)}</td><td class="num">${r.count}</td><td class="num">${duration(r.time)}</td></tr>`).join('');
    }

    async function load() {
        const byTime = $('prMeasure').value === 'time';
        try {
            if (state.types === null) await loadTypes();
            const kinds = [['UserId', 'People'], ['ItemType', 'Types'], ['ClientName', 'Apps'], ['DeviceName', 'Devices'], ['PlaybackMethod', 'Playback method']];
            const [users, daily, hourly, shows, movies, ...breakdowns] = await Promise.all([
                get('user_activity'),
                get('PlayActivity', { dataType: byTime ? 'time' : 'count' }),
                get('HourlyReport'),
                get('GetTvShowsReport'),
                get('MoviesReport'),
                ...kinds.map(([k]) => get(`${k}/BreakdownReport`))
            ]);
            users.forEach(u => colorFor(u.user_id));
            renderTiles(users);
            renderUsers(users);
            renderDays(daily, byTime);
            renderHeat(hourly);
            $('prBreakdowns').innerHTML = kinds.map(([, title], i) => bars(title, breakdowns[i], byTime)).join('');
            $('prShows').innerHTML = top(shows, byTime);
            $('prMovies').innerHTML = top(movies, byTime);
            $('prDayDetail').innerHTML = '';
        } catch (e) {
            console.error('[Playback Reporting]', e);
            $('prTiles').innerHTML = '<p class="pr-empty">Could not load the reports.</p>';
        }
    }

    view.addEventListener('viewshow', () => {
        if (!$('prEnd').value) $('prEnd').value = localDate(new Date());
        load();
    });
    for (const id of ['prDays', 'prEnd', 'prMeasure']) {
        $(id).addEventListener('change', load);
    }
    $('prTypes').addEventListener('change', load);
    $('prDaysChart').addEventListener('click', e => {
        const seg = e.target.closest('[data-user]');
        if (seg) showDay(seg.dataset.user, seg.dataset.name, seg.dataset.date);
    });
}
