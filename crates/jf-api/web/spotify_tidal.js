// Spotify and Tidal dashboard page: which services are set up, the
// redirect URL to register in each app, and how many people linked.

function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

export default function (view) {
    const body = view.querySelector('#stProviders');
    const notes = view.querySelector('#stNotes');

    async function load() {
        const s = await ApiClient.getJSON(ApiClient.getUrl('Streaming/Status'));
        body.innerHTML = s.Providers.map(p => `<tr>
            <td>${esc(p.Name)}</td>
            <td>${p.Configured ? 'Yes' : 'No'}</td>
            <td><code>${esc(p.RedirectUri)}</code></td>
            <td>${esc(p.LinkedUsers)}</td></tr>`).join('');
        const lines = [`People link their own accounts at <a href="${esc(s.AccountsPage)}" target="_blank">${esc(s.AccountsPage)}</a>.`];
        if (!s.PublicUrlSet) {
            lines.push('The redirect URL follows the address this page was opened on. Set <code>JELLYFIN_RS_PUBLIC_URL</code> so it stays the same from every address.');
        }
        notes.innerHTML = lines.join(' ');
    }

    view.addEventListener('viewshow', load);
}
