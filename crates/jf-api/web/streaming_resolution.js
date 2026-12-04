// Streaming resolution dashboard page: a "Max resolution" for each user,
// kept as MaxStreamingHeight in their user configuration.

const CHOICES = [[0, 'Auto'], [2160, '4K'], [1440, '1440p'], [1080, '1080p'], [720, '720p'], [480, '480p']];

function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

export default function (view) {
    const body = view.querySelector('#srUsers');

    async function load() {
        const users = await ApiClient.getUsers();
        body.innerHTML = users.map(u => {
            const cur = (u.Configuration && u.Configuration.MaxStreamingHeight) || 0;
            const opts = CHOICES.map(([h, n]) =>
                `<option value="${h}"${h === cur ? ' selected' : ''}>${n}</option>`).join('');
            return `<tr><td>${esc(u.Name)}</td><td><select data-id="${esc(u.Id)}">${opts}</select></td><td class="sr-saved"></td></tr>`;
        }).join('');
        body.querySelectorAll('select').forEach(sel => sel.addEventListener('change', async () => {
            const note = sel.closest('tr').querySelector('.sr-saved');
            note.textContent = 'Saving…';
            try {
                const u = await ApiClient.getUser(sel.dataset.id);
                const config = Object.assign({}, u.Configuration, { MaxStreamingHeight: parseInt(sel.value, 10) });
                await ApiClient.updateUserConfiguration(u.Id, config);
                note.textContent = 'Saved';
            } catch (e) {
                note.textContent = 'Could not save';
            }
        }));
    }

    view.addEventListener('viewshow', load);
}
