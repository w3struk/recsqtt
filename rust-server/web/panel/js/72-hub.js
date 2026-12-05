        let vkTokensCache = [];
        let vkTokensLoaded = false;
        let vkTokensLoading = null;
        let editingVkTokenId = null;

        async function ensureVkTokensLoaded(force = false) {
            if (!force && vkTokensLoaded) return vkTokensCache;
            if (vkTokensLoading) return vkTokensLoading;
            vkTokensLoading = (async () => {
                try {
                    const r = await api('/api/vk-tokens');
                    if (r.ok) {
                        vkTokensCache = await r.json() || [];
                        vkTokensLoaded = true;
                    }
                } catch (e) {
                    // Network errors are already surfaced by api(); keep the
                    // cached registry so the dialogs still open.
                }
                return vkTokensCache;
            })();
            try {
                return await vkTokensLoading;
            } finally {
                vkTokensLoading = null;
            }
        }

        function vkTokenDisplay(id) {
            const token = (vkTokensCache || []).find(t => t.id === id);
            if (!token) return '';
            const name = token.user_id ? 'VK uid ' + token.user_id : 'VK-токен';
            return name + (token.preview ? ' · ' + token.preview : '');
        }

        function vkTokenOptionsHtml(selectedId, emptyLabel) {
            const options = [`<option value="">${esc(emptyLabel)}</option>`];
            for (const token of (vkTokensCache || [])) {
                const name = (token.user_id ? 'VK uid ' + token.user_id : 'VK-токен')
                    + (token.preview ? ' · ' + token.preview : '');
                options.push(`<option value="${esc(token.id)}"${token.id === selectedId ? ' selected' : ''}>${esc(name)}</option>`);
            }
            return options.join('');
        }

        async function loadVkTokensPage() {
            await ensureVkTokensLoaded(true);
            if (!(window.clientsData || []).length || !(window.groupsData || []).length) {
                await loadClients();
            }
            renderVkTokensPage();
        }

        function tokenAssignmentCounts() {
            const counts = new Map();
            const ensure = id => {
                if (!counts.has(id)) counts.set(id, { clients: 0, groups: 0 });
                return counts.get(id);
            };
            for (const client of (window.clientsData || [])) {
                if (client.token_source === 'client' && client.token_id) {
                    ensure(client.token_id).clients++;
                }
            }
            for (const group of (window.groupsData || [])) {
                if (group.token_source === 'group' && group.token_id) {
                    ensure(group.token_id).groups++;
                }
            }
            return counts;
        }

        function renderVkTokensPage() {
            const container = document.getElementById('tokensTableBody');
            if (!container) return;

            const counts = tokenAssignmentCounts();
            let assignedClients = 0;
            let assignedGroups = 0;
            let unassigned = 0;
            for (const token of vkTokensCache) {
                const count = counts.get(token.id) || { clients: 0, groups: 0 };
                assignedClients += count.clients;
                assignedGroups += count.groups;
                if (!count.clients && !count.groups) unassigned++;
            }
            const setText = (id, value) => {
                const el = document.getElementById(id);
                if (el) el.textContent = value;
            };
            setText('tokensStatTotal', vkTokensCache.length);
            setText('tokensStatClients', assignedClients);
            setText('tokensStatGroups', assignedGroups);
            setText('tokensStatUnassigned', unassigned);

            if (!vkTokensCache.length) {
                container.innerHTML = '<tr><td colspan="4" class="table-empty">В реестре пока нет токенов. Добавьте первый в форме ниже.</td></tr>';
                return;
            }

            container.innerHTML = vkTokensCache.map(token => {
                const count = counts.get(token.id) || { clients: 0, groups: 0 };
                if (editingVkTokenId === token.id) {
                    return `
                    <tr>
                        <td colspan="4" data-label="Токен">
                            <div class="token-edit-row">
                                <input id="vkTokenEditUserId" inputmode="numeric" maxlength="20" autocomplete="off" spellcheck="false" value="${esc(token.user_id || '')}" placeholder="VK user id (обязательно)">
                                <input id="vkTokenEditToken" type="password" maxlength="4096" autocomplete="off" spellcheck="false" placeholder="Новый токен (пусто = не менять)">
                                <button class="btn btn-ghost" onclick="cancelEditVkToken()">Отмена</button>
                                <button class="btn btn-primary" onclick="saveVkTokenEntry('${esc(token.id)}')">Сохранить</button>
                            </div>
                        </td>
                    </tr>`;
                }
                const mask = token.preview && token.preview !== '…' ? token.preview : '—';
                return `
                <tr>
                    <td data-label="VK user id"><div class="client-cell"><div class="client-avatar">VK</div><div style="min-width:0"><span class="client-name">${esc(token.user_id ? 'VK uid ' + token.user_id : 'VK-токен')}</span><span class="client-pass">${esc(String(token.id || '').slice(0, 8))}</span></div></div></td>
                    <td data-label="Маска токена"><span class="client-pass">${esc(mask)}</span></td>
                    <td data-label="Назначено"><span class="cell-main">${count.clients} ${pluralRu(count.clients, 'клиент', 'клиента', 'клиентов')}</span><span class="cell-sub">${count.groups} ${pluralRu(count.groups, 'группа', 'группы', 'групп')}</span></td>
                    <td data-label="Действия"><div class="row-actions">
                        <button type="button" class="icon-btn" title="Изменить" aria-label="Изменить" onclick="startEditVkToken('${esc(token.id)}')">
                            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"></path><path d="M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z"></path></svg>
                        </button>
                        <button type="button" class="icon-btn danger" title="Удалить" aria-label="Удалить" onclick="deleteVkTokenEntry('${esc(token.id)}')">
                            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"></polyline><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"></path></svg>
                        </button>
                    </div></td>
                </tr>`;
            }).join('');
        }

        function startEditVkToken(id) {
            editingVkTokenId = id;
            renderVkTokensPage();
            document.getElementById('vkTokenEditUserId')?.focus();
        }

        function cancelEditVkToken() {
            editingVkTokenId = null;
            renderVkTokensPage();
        }

        function validateVkTokenForm(token, userId) {
            if (!/^[0-9]{1,20}$/.test(userId)) {
                showToast('Укажите VK user id (только цифры, до 20)', 'error');
                return false;
            }
            if (token && (/\s/.test(token) || token.length > 4096)) {
                showToast('VK токен не должен содержать пробелы и должен быть короче 4097 символов', 'error');
                return false;
            }
            return true;
        }

        async function createVkTokenEntry() {
            const token = (document.getElementById('vkTokenNewToken')?.value || '').trim();
            const userId = (document.getElementById('vkTokenNewUserId')?.value || '').trim();
            if (!token) {
                showToast('Введите VK токен', 'error');
                return;
            }
            if (!validateVkTokenForm(token, userId)) return;

            const r = await api('/api/vk-tokens', {
                method: 'POST',
                body: JSON.stringify({ user_id: userId, token: token })
            });
            if (!r.ok) {
                showToast(await r.text(), 'error');
                return;
            }
            document.getElementById('vkTokenNewToken').value = '';
            document.getElementById('vkTokenNewUserId').value = '';
            await ensureVkTokensLoaded(true);
            await loadClients();
            renderVkTokensPage();
            showToast('Токен добавлен');
        }

        async function saveVkTokenEntry(id) {
            const token = (document.getElementById('vkTokenEditToken')?.value || '').trim();
            const userId = (document.getElementById('vkTokenEditUserId')?.value || '').trim();
            if (!validateVkTokenForm(token, userId)) return;

            const payload = { user_id: userId };
            if (token) payload.token = token;
            const r = await api('/api/vk-tokens/' + encodeURIComponent(id), {
                method: 'PUT',
                body: JSON.stringify(payload)
            });
            if (!r.ok) {
                showToast(await r.text(), 'error');
                return;
            }
            editingVkTokenId = null;
            await ensureVkTokensLoaded(true);
            await loadClients();
            renderVkTokensPage();
            showToast('Токен сохранён');
        }

        async function deleteVkTokenEntry(id) {
            const token = (vkTokensCache || []).find(t => t.id === id);
            const name = token && token.user_id ? 'VK uid ' + token.user_id : 'VK-токен';
            if (!confirm(`Удалить токен ${name}? Назначения клиентов и групп будут сняты.`)) return;
            const r = await api('/api/vk-tokens/' + encodeURIComponent(id), { method: 'DELETE' });
            if (!r.ok) {
                showToast(await r.text(), 'error');
                return;
            }
            if (editingVkTokenId === id) editingVkTokenId = null;
            await ensureVkTokensLoaded(true);
            await loadClients();
            renderVkTokensPage();
            showToast('Токен удалён');
        }

        async function copyHubClientLink(password, btn = null) {
            const client = (window.clientsData || []).find(c => c.password === password);
            if (!client) return;
            const link = client.link || '';
            if (!link) { showToast(client.link_error || 'Ссылка клиента недоступна', "error"); return; }
            if (await copyToClipboard(link)) {
                showToast("Ссылка скопирована");
                if (btn) {
                    const orig = btn.innerHTML;
                    btn.innerHTML = `<svg width="20" height="20" viewBox="0 0 24 24" fill="none" style="stroke:var(--success)" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"></polyline></svg>`;
                    setTimeout(() => { btn.innerHTML = orig; }, 1500);
                }
            } else {
                showToast("Не удалось скопировать", "error");
            }
        }
