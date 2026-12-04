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

        async function openLinksAndTokensDlg() {
            editingVkTokenId = null;
            await ensureVkTokensLoaded(true);
            renderVkTokensList();
            document.getElementById('linksAndTokensDlg').showModal();
        }

        function renderVkTokensList() {
            const container = document.getElementById('vkTokensList');
            if (!container) return;
            if (!vkTokensCache.length) {
                container.innerHTML = '<div style="color: var(--text-muted); font-size: 13px; padding: 8px 0;">В реестре пока нет токенов. Добавьте первый ниже.</div>';
                return;
            }
            container.innerHTML = vkTokensCache.map(token => {
                if (editingVkTokenId === token.id) {
                    return `
                    <div style="background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 10px;">
                        <div class="hub-field-row" style="flex-wrap: wrap;">
                            <input id="vkTokenEditUserId" class="hub-field-input" inputmode="numeric" maxlength="20" autocomplete="off" spellcheck="false" value="${esc(token.user_id || '')}" placeholder="VK user id (обязательно)">
                            <input id="vkTokenEditToken" class="hub-field-input" type="password" maxlength="4096" autocomplete="off" spellcheck="false" placeholder="Новый токен (пусто = не менять)">
                        </div>
                        <div style="display: flex; justify-content: flex-end; gap: 8px; margin-top: 8px;">
                            <button class="btn btn-ghost" onclick="cancelEditVkToken()">Отмена</button>
                            <button class="btn btn-primary" onclick="saveVkTokenEntry('${esc(token.id)}')">Сохранить</button>
                        </div>
                    </div>`;
                }
                return `
                <div style="background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 10px 12px; display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap;">
                    <div style="min-width: 0;">
                        <div style="font-weight: 600; font-size: 14px; color: var(--text-main); overflow-wrap: anywhere;">${esc(token.user_id ? 'VK uid ' + token.user_id : 'VK-токен')}</div>
                        <div style="font-size: 12px; color: var(--text-muted); overflow-wrap: anywhere;">${esc(token.preview || '—')}</div>
                    </div>
                    <div style="display: flex; gap: 8px; flex-shrink: 0;">
                        <button class="btn btn-ghost" onclick="startEditVkToken('${esc(token.id)}')">Изменить</button>
                        <button class="btn btn-ghost" style="color: var(--danger);" onclick="deleteVkTokenEntry('${esc(token.id)}')">Удалить</button>
                    </div>
                </div>`;
            }).join('');
        }

        function startEditVkToken(id) {
            editingVkTokenId = id;
            renderVkTokensList();
            document.getElementById('vkTokenEditUserId')?.focus();
        }

        function cancelEditVkToken() {
            editingVkTokenId = null;
            renderVkTokensList();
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
            renderVkTokensList();
            await loadClients();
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
            renderVkTokensList();
            await loadClients();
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
            renderVkTokensList();
            await loadClients();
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
