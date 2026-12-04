        let currentHubFilterQuery = '';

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
            return (token.label || 'VK-токен') + (token.preview ? ' · ' + token.preview : '');
        }

        function vkTokenOptionsHtml(selectedId, emptyLabel) {
            const options = [`<option value="">${esc(emptyLabel)}</option>`];
            for (const token of (vkTokensCache || [])) {
                const label = (token.label || 'VK-токен')
                    + (token.preview ? ' · ' + token.preview : '')
                    + (token.user_id ? ' · uid ' + token.user_id : '');
                options.push(`<option value="${esc(token.id)}"${token.id === selectedId ? ' selected' : ''}>${esc(label)}</option>`);
            }
            return options.join('');
        }

        function handleHubSearch(val) {
            currentHubFilterQuery = (val || '').trim();
            const clearBtn = document.getElementById('hubSearchClearBtn');
            if (clearBtn) clearBtn.style.display = currentHubFilterQuery ? 'inline-flex' : 'none';
            renderHubClientsList();
        }

        function clearHubSearch() {
            const input = document.getElementById('hubSearchInput');
            if (input) input.value = '';
            const clearBtn = document.getElementById('hubSearchClearBtn');
            if (clearBtn) clearBtn.style.display = 'none';
            currentHubFilterQuery = '';
            renderHubClientsList();
        }

        async function openLinksAndTokensDlg() {
            currentHubFilterQuery = '';
            const searchInput = document.getElementById('hubSearchInput');
            if (searchInput) searchInput.value = '';
            const clearBtn = document.getElementById('hubSearchClearBtn');
            if (clearBtn) clearBtn.style.display = 'none';

            editingVkTokenId = null;
            await ensureVkTokensLoaded(true);
            renderVkTokensList();
            renderHubClientsList();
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
                            <input id="vkTokenEditLabel" class="hub-field-input" maxlength="64" value="${esc(token.label || '')}" placeholder="Название">
                            <input id="vkTokenEditToken" class="hub-field-input" type="password" maxlength="4096" autocomplete="off" spellcheck="false" placeholder="Новый токен (пусто = не менять)">
                            <input id="vkTokenEditUserId" class="hub-field-input" inputmode="numeric" maxlength="20" autocomplete="off" spellcheck="false" value="${esc(token.user_id || '')}" placeholder="VK user id (пусто = сбросить)">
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
                        <div style="font-weight: 600; font-size: 14px; color: var(--text-main); overflow-wrap: anywhere;">${esc(token.label || 'VK-токен')}</div>
                        <div style="font-size: 12px; color: var(--text-muted); overflow-wrap: anywhere;">${esc(token.preview || '')} · user id: ${token.user_id ? esc(token.user_id) : '—'}</div>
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
            document.getElementById('vkTokenEditLabel')?.focus();
        }

        function cancelEditVkToken() {
            editingVkTokenId = null;
            renderVkTokensList();
        }

        function validateVkTokenForm(label, token, userId) {
            if (!label) {
                showToast('Укажите название токена', 'error');
                return false;
            }
            if (label.length > 64) {
                showToast('Название токена должно быть короче 65 символов', 'error');
                return false;
            }
            if (token && (/\s/.test(token) || token.length > 4096)) {
                showToast('VK токен не должен содержать пробелы и должен быть короче 4097 символов', 'error');
                return false;
            }
            if (userId && !/^[0-9]{1,20}$/.test(userId)) {
                showToast('VK user id: только цифры, до 20 символов', 'error');
                return false;
            }
            return true;
        }

        async function createVkTokenEntry() {
            const label = (document.getElementById('vkTokenNewLabel')?.value || '').trim();
            const token = (document.getElementById('vkTokenNewToken')?.value || '').trim();
            const userId = (document.getElementById('vkTokenNewUserId')?.value || '').trim();
            if (!token) {
                showToast('Введите VK токен', 'error');
                return;
            }
            if (!validateVkTokenForm(label, token, userId)) return;

            const r = await api('/api/vk-tokens', {
                method: 'POST',
                body: JSON.stringify({ label: label, token: token, user_id: userId || null })
            });
            if (!r.ok) {
                showToast(await r.text(), 'error');
                return;
            }
            document.getElementById('vkTokenNewLabel').value = '';
            document.getElementById('vkTokenNewToken').value = '';
            document.getElementById('vkTokenNewUserId').value = '';
            await ensureVkTokensLoaded(true);
            renderVkTokensList();
            await loadClients();
            renderHubClientsList();
            showToast('Токен добавлен');
        }

        async function saveVkTokenEntry(id) {
            const label = (document.getElementById('vkTokenEditLabel')?.value || '').trim();
            const token = (document.getElementById('vkTokenEditToken')?.value || '').trim();
            const userId = (document.getElementById('vkTokenEditUserId')?.value || '').trim();
            if (!validateVkTokenForm(label, token, userId)) return;

            const payload = { label: label, user_id: userId };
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
            renderHubClientsList();
            showToast('Токен сохранён');
        }

        async function deleteVkTokenEntry(id) {
            const token = (vkTokensCache || []).find(t => t.id === id);
            const name = token ? (token.label || 'VK-токен') : 'VK-токен';
            if (!confirm(`Удалить токен «${name}»? Назначения клиентов и групп будут сняты.`)) return;
            const r = await api('/api/vk-tokens/' + encodeURIComponent(id), { method: 'DELETE' });
            if (!r.ok) {
                showToast(await r.text(), 'error');
                return;
            }
            if (editingVkTokenId === id) editingVkTokenId = null;
            await ensureVkTokensLoaded(true);
            renderVkTokensList();
            await loadClients();
            renderHubClientsList();
            showToast('Токен удалён');
        }

        function renderHubClientsList() {
            const container = document.getElementById('hubClientsList');
            if (!container) return;
            const allClients = window.clientsData || [];
            if (!allClients.length) {
                container.innerHTML = '<div style="color: var(--text-muted); text-align: center; padding: 24px;">Нет созданных клиентов</div>';
                return;
            }

            const groupMap = new Map();
            (window.groupsData || []).forEach(g => {
                if (g && g.id) groupMap.set(g.id, g.name || '');
            });

            let displayClients = [];
            const q = currentHubFilterQuery;

            if (!q) {
                displayClients = allClients.map(c => ({
                    client: c,
                    groupName: c.group_id ? (groupMap.get(c.group_id) || '') : '',
                    score: 0
                }));
            } else {
                const bracketMatch = q.match(/^(.*?)\((.*?)\)(.*)$/);
                let mode = 'name_only';
                let namePart = '';
                let groupPart = '';

                if (bracketMatch) {
                    const outside = (bracketMatch[1] + ' ' + bracketMatch[3]).trim();
                    const inside = bracketMatch[2].trim();
                    if (!outside) {
                        mode = 'group_only';
                        groupPart = inside;
                    } else {
                        mode = 'name_and_group';
                        namePart = outside;
                        groupPart = inside;
                    }
                } else {
                    const openIdx = q.lastIndexOf('(');
                    if (openIdx !== -1) {
                        const outside = q.slice(0, openIdx).trim();
                        const inside = q.slice(openIdx + 1).trim();
                        if (!outside) {
                            mode = 'group_only';
                            groupPart = inside;
                        } else {
                            mode = 'name_and_group';
                            namePart = outside;
                            groupPart = inside;
                        }
                    } else {
                        mode = 'name_only';
                        namePart = q;
                    }
                }

                const scored = [];
                for (const c of allClients) {
                    const gName = c.group_id ? (groupMap.get(c.group_id) || '') : '';
                    const cName = c.name || 'Клиент';
                    let score = 0;

                    if (mode === 'name_only') {
                        score = calcMatchScore(cName, namePart);
                    } else if (mode === 'group_only') {
                        if (c.group_id && gName) {
                            if (!groupPart) {
                                score = 100;
                            } else {
                                score = calcMatchScore(gName, groupPart);
                            }
                        }
                    } else if (mode === 'name_and_group') {
                        const nScore = namePart ? calcMatchScore(cName, namePart) : 0;
                        const gScore = (groupPart && gName) ? calcMatchScore(gName, groupPart) : 0;
                        if (nScore > 0 && gScore > 0) {
                            score = 2000 + nScore + gScore;
                        } else if (nScore > 0) {
                            score = nScore;
                        } else if (gScore > 0) {
                            score = gScore;
                        }
                    }

                    if (score > 0) {
                        scored.push({ client: c, groupName: gName, score });
                    }
                }

                scored.sort((a, b) => b.score - a.score);
                displayClients = scored;
            }

            if (!displayClients.length) {
                container.innerHTML = `<div style="color: var(--text-muted); text-align: center; padding: 24px;">По запросу «<b>${esc(q)}</b>» ничего не найдено</div>`;
                return;
            }

            container.innerHTML = displayClients.map(item => {
                const c = item.client;
                const groupName = item.groupName;
                const link = c.link || '';
                let badge = '';
                if (c.workers && c.workers >= 3) {
                    badge += ` <span class="badge active" style="font-size: 11px;">Потоки: ${c.workers}</span>`;
                }
                const displayName = groupName ? `${c.name || 'Клиент'} (${groupName})` : (c.name || 'Клиент');

                return `
                <div style="background: var(--surface); border: 1px solid var(--border); border-radius: 12px; padding: 12px 14px; display: flex; flex-direction: column; gap: 8px;">
                    <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap;">
                        <div style="display: flex; align-items: center; gap: 10px;">
                            <span style="font-weight: 600; font-size: 14px; color: var(--text-main);">${esc(displayName)}</span>
                            ${badge}
                        </div>
                    </div>
                    ${link ? `
                    <div style="display: flex; gap: 8px; align-items: center;">
                        <input readonly value="${esc(link)}" style="flex: 1; height: 40px; font-size: 12px; font-family: ui-monospace, SFMono-Regular, Consolas, monospace; padding: 0 10px; background: var(--surface-hover); color: var(--text-muted); border-radius: 8px;" onclick="this.select()">
                        <button class="btn btn-ghost" style="height: 40px; width: 44px; padding: 0; display: flex; align-items: center; justify-content: center; flex-shrink: 0; border: 1px solid var(--border); border-radius: 8px;" onclick="copyHubClientLink('${esc(c.password)}', this)" title="Копировать ссылку">
                            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="color: var(--primary);"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path></svg>
                        </button>
                        <button class="btn btn-ghost" style="height: 40px; width: 44px; padding: 0; display: flex; align-items: center; justify-content: center; flex-shrink: 0; border: 1px solid var(--border); border-radius: 8px;" onclick="openQrModalForClient('${esc(c.password)}')" title="QR-код">
                            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" style="color: var(--primary);"><rect x="3" y="3" width="7" height="7"></rect><rect x="14" y="3" width="7" height="7"></rect><rect x="14" y="14" width="7" height="7"></rect><rect x="3" y="14" width="7" height="7"></rect><path d="M7 7h.01M17 7h.01M7 17h.01M17 17h.01"></path></svg>
                        </button>
                    </div>` : `
                    <div style="color: var(--danger); font-size: 12px;">${esc(c.link_error || 'Ссылка клиента недоступна')}</div>`}
                </div>
                `;
            }).join('');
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
