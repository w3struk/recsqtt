        let currentHubFilterQuery = '';
        const hubSelectedPasswords = new Set();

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
            hubSelectedPasswords.clear();
            currentHubFilterQuery = '';
            const searchInput = document.getElementById('hubSearchInput');
            if (searchInput) searchInput.value = '';
            const clearBtn = document.getElementById('hubSearchClearBtn');
            if (clearBtn) clearBtn.style.display = 'none';

            const workersInput = document.getElementById('hubWorkersInput');
            if (workersInput) workersInput.value = '0';
            const selectAll = document.getElementById('hubSelectAll');
            if (selectAll) selectAll.checked = false;

            editingVkTokenId = null;
            await ensureVkTokensLoaded(true);
            renderVkTokensList();
            renderHubClientsList();
            updateHubSelectedCount();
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

        async function applyHubWorkersDirect() {
            const input = document.getElementById('hubWorkersInput');
            const w = parseInt(input ? input.value : '0', 10);
            if (isNaN(w) || w < 0 || (w > 0 && w < 3) || w > 100) {
                showToast("Число потоков должно быть 0 (клиентские) или от 3 до 100", "error");
                return;
            }
            promptBatchAction('workers');
        }

        function renderHubClientsList(preservedChecked = null) {
            const container = document.getElementById('hubClientsList');
            if (!container) return;
            if (preservedChecked !== null) {
                hubSelectedPasswords.clear();
                preservedChecked.forEach(p => hubSelectedPasswords.add(p));
            }
            const allClients = window.clientsData || [];
            if (!allClients.length) {
                container.innerHTML = '<div style="color: var(--text-muted); text-align: center; padding: 24px;">Нет созданных клиентов</div>';
                updateHubSelectedCount();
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
                updateHubSelectedCount();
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
                const isChecked = hubSelectedPasswords.has(c.password);
                const displayName = groupName ? `${c.name || 'Клиент'} (${groupName})` : (c.name || 'Клиент');

                return `
                <div style="background: var(--surface); border: 1px solid var(--border); border-radius: 12px; padding: 12px 14px; display: flex; flex-direction: column; gap: 8px;">
                    <div style="display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap;">
                        <div style="display: flex; align-items: center; gap: 10px;">
                            <input type="checkbox" class="hub-client-cb" value="${esc(c.password)}" ${isChecked ? 'checked' : ''} onchange="handleHubClientCbChange(this)" style="width: 16px; height: 16px; cursor: pointer; accent-color: var(--primary);">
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

            updateHubSelectedCount();
        }

        function handleHubClientCbChange(cb) {
            if (cb.checked) {
                hubSelectedPasswords.add(cb.value);
            } else {
                hubSelectedPasswords.delete(cb.value);
            }
            updateHubSelectedCount();
        }

        function toggleSelectAllHubClients(checked) {
            const cbs = document.querySelectorAll('.hub-client-cb');
            cbs.forEach(cb => {
                cb.checked = checked;
                if (checked) {
                    hubSelectedPasswords.add(cb.value);
                } else {
                    hubSelectedPasswords.delete(cb.value);
                }
            });
            updateHubSelectedCount();
        }

        function updateHubSelectedCount() {
            const visibleCbs = document.querySelectorAll('.hub-client-cb');
            const checkedCount = hubSelectedPasswords.size;
            const countEl = document.getElementById('hubSelectedCount');
            if (countEl) countEl.textContent = `(${checkedCount} выбрано)`;
            const selectAll = document.getElementById('hubSelectAll');
            if (selectAll) {
                selectAll.checked = (visibleCbs.length > 0 && Array.from(visibleCbs).every(cb => cb.checked));
            }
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

        let currentBatchAction = null;

        function promptBatchAction(action) {
            if (!hubSelectedPasswords.size) {
                const checkedCbs = Array.from(document.querySelectorAll('.hub-client-cb:checked'));
                checkedCbs.forEach(cb => hubSelectedPasswords.add(cb.value));
            }
            if (!hubSelectedPasswords.size) {
                showToast("Выберите хотя бы одного клиента", "error");
                return;
            }
            const count = hubSelectedPasswords.size;
            const titleEl = document.getElementById('batchConfirmTitle');
            const msgEl = document.getElementById('batchConfirmMessage');
            const submitBtn = document.getElementById('batchConfirmSubmitBtn');

            if (action === 'workers') {
                const w = parseInt(document.getElementById('hubWorkersInput')?.value || '0', 10);
                if (isNaN(w) || w < 0 || (w > 0 && w < 3) || w > 100) {
                    showToast("Число потоков должно быть 0 или от 3 до 100", "error");
                    return;
                }
                titleEl.textContent = "Установить число потоков";
                msgEl.textContent = `Установить число потоков (${w === 0 ? 'Клиентские настройки (0)' : w}) для выбранных клиентов (${count} шт.)?`;
                submitBtn.textContent = "Установить число потоков";
                submitBtn.className = "btn btn-primary";
            } else if (action === 'clear-workers') {
                titleEl.textContent = "Сбросить число потоков";
                msgEl.textContent = `Сбросить число потоков до клиентских настроек (0) для выбранных клиентов (${count} шт.)?`;
                submitBtn.textContent = "Сбросить число потоков";
                submitBtn.className = "btn btn-danger";
            }
            currentBatchAction = action;
            submitBtn.onclick = executeBatchAction;
            document.getElementById('batchConfirmDlg').showModal();
        }

        async function executeBatchAction() {
            const action = currentBatchAction;
            if (!action) return;
            const checkedPasses = Array.from(hubSelectedPasswords);
            const clients = (window.clientsData || []).filter(c => checkedPasses.includes(c.password));

            const submitBtn = document.getElementById('batchConfirmSubmitBtn');
            submitBtn.disabled = true;
            submitBtn.textContent = "Применение...";

            let workersVal = null;

            if (action === 'workers') {
                workersVal = parseInt(document.getElementById('hubWorkersInput')?.value || '0', 10) || 0;
            } else if (action === 'clear-workers') {
                workersVal = 0;
                const winp = document.getElementById('hubWorkersInput');
                if (winp) winp.value = '0';
            }

            try {
                let successCount = 0;
                for (const c of clients) {
                    let remainingDays = 0;
                    if (c.expires) {
                        remainingDays = Math.max(1, Math.ceil((c.expires * 1000 - Date.now()) / 86400000));
                    }
                    const payload = {
                        name: c.name || '',
                        group_id: c.group_id || '',
                        days: c.expires ? remainingDays : 0,
                        peer_port: c.peer_port || window.serverDefaultPeerPort || 46000,
                        local_port: c.local_port || 0,
                        workers: (workersVal !== null) ? workersVal : (c.workers || 0)
                    };
                    const r = await api("/api/clients/" + encodeURIComponent(c.password), {
                        method: "POST",
                        body: JSON.stringify(payload)
                    });
                    if (r.ok) {
                        successCount++;
                    }
                }
                document.getElementById('batchConfirmDlg').close();
                showToast(`Обновлено клиентов: ${successCount} из ${clients.length}`);
                await loadClients();
                renderHubClientsList();
                updateHubSelectedCount();
            } finally {
                submitBtn.disabled = false;
                submitBtn.className = "btn btn-primary";
                submitBtn.textContent = "Подтвердить";
                currentBatchAction = null;
            }
        }
