        let groupWorkersDirty = false;

        function markGroupWorkersDirty() {
            groupWorkersDirty = true;
        }

        function openEditClientDlgByIndex(idx) {
            if (window.clientsData && window.clientsData[idx]) {
                openEditClientDlg(window.clientsData[idx]);
            }
        }

        function openEditClientDlgByPassword(password) {
            const c = (window.clientsData || []).find(x => x.password === password);
            if (c) openEditClientDlg(c);
        }

        async function openNewGroupDlg() {
            document.getElementById('groupNameInput').value = 'Группа' + Math.floor(100 + Math.random() * 900);
            const workersInput = document.getElementById('newGroupWorkersInput');
            if (workersInput) workersInput.value = '0';
            await ensureVkTokensLoaded(true);
            const tokenSelect = document.getElementById('newGroupTokenSelect');
            if (tokenSelect) {
                tokenSelect.innerHTML = vkTokenOptionsHtml('', 'без токена');
            }
            document.getElementById('newGroupDlg').showModal();
        }

        // Group workers are a default for members; 0 means "no default" and the
        // per-client settings apply. Return null when the input is invalid.
        function parseGroupWorkersInput(inputId) {
            const raw = (document.getElementById(inputId)?.value || '0').trim();
            const value = Number(raw);
            if (!Number.isInteger(value) || value < 0 || (value > 0 && value < 3) || value > 100) {
                showToast("Число потоков должно быть 0 (клиентские) или от 3 до 100", "error");
                return null;
            }
            return value;
        }

        async function createGroup() {
            const name = document.getElementById('groupNameInput').value.trim();
            if (!name) { showToast("Укажите имя группы", "error"); return; }
            const tokenId = (document.getElementById('newGroupTokenSelect')?.value || '').trim();
            const workers = parseGroupWorkersInput('newGroupWorkersInput');
            if (workers === null) return;
            const btn = document.getElementById('createGroupBtn');
            btn.disabled = true;
            try {
                let r = await api("/api/groups", {
                    method: "POST",
                    body: JSON.stringify({ name: name, vk_token_id: tokenId || null, workers: workers })
                });
                if (r.ok) {
                    showToast("Группа создана");
                    document.getElementById('newGroupDlg').close();
                    loadClients();
                } else {
                    showToast(await r.text(), "error");
                }
            } finally {
                btn.disabled = false;
            }
        }

        let isGroupInlineEditing = false;
        function exitGroupInlineEdit() {
            isGroupInlineEditing = false;
            const titleEl = document.getElementById('groupDlgTitle');
            const inputEl = document.getElementById('groupDlgTitleInput');
            const btnEl = document.getElementById('groupDlgEditBtn');
            if (titleEl) titleEl.style.display = '';
            if (inputEl) inputEl.style.display = 'none';
            if (btnEl) {
                btnEl.title = "Переименовать";
                btnEl.style.color = "var(--text-muted)";
                btnEl.innerHTML = `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"></path><path d="M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z"></path></svg>`;
            }
        }

        async function toggleGroupInlineEdit() {
            const titleEl = document.getElementById('groupDlgTitle');
            const inputEl = document.getElementById('groupDlgTitleInput');
            const btnEl = document.getElementById('groupDlgEditBtn');
            if (!titleEl || !inputEl || !btnEl) return;

            if (!isGroupInlineEditing) {
                isGroupInlineEditing = true;
                inputEl.value = titleEl.textContent.trim();
                titleEl.style.display = 'none';
                inputEl.style.display = 'inline-block';
                inputEl.focus();
                inputEl.select();
                btnEl.title = "Сохранить";
                btnEl.style.color = "var(--primary)";
                btnEl.innerHTML = `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"></polyline></svg>`;
            } else {
                const newName = inputEl.value.trim();
                if (!newName) {
                    showToast("Имя группы не может быть пустым", "error");
                    return;
                }
                const groupId = window.currentViewingGroupId;
                if (!groupId) return;
                btnEl.disabled = true;
                try {
                    let r = await api("/api/groups/" + encodeURIComponent(groupId), {
                        method: "PUT",
                        body: JSON.stringify({ name: newName })
                    });
                    if (r.ok) {
                        showToast("Группа переименована");
                        titleEl.textContent = newName;
                        exitGroupInlineEdit();
                        await loadClients();
                        if (window.currentViewingGroupId) refreshCurrentGroupDlgView();
                    } else {
                        showToast(await r.text(), "error");
                    }
                } finally {
                    btnEl.disabled = false;
                }
            }
        }

        function handleGroupSearchInput(val) {
            const clearBtn = document.getElementById('groupsSearchClearBtn');
            if (clearBtn) clearBtn.style.display = val.trim() ? 'block' : 'none';
            renderGroupsTable();
        }

        function clearGroupSearchInput() {
            const input = document.getElementById('groupsSearchInput');
            if (input) {
                input.value = '';
                const clearBtn = document.getElementById('groupsSearchClearBtn');
                if (clearBtn) clearBtn.style.display = 'none';
                renderGroupsTable();
                input.focus();
            }
        }

        function handleGroupSearch(val) {
            const clearBtn = document.getElementById('groupSearchClearBtn');
            if (clearBtn) clearBtn.style.display = val.trim() ? 'block' : 'none';
            refreshCurrentGroupDlgView();
        }

        function clearGroupSearch() {
            const input = document.getElementById('groupSearchInput');
            if (input) {
                input.value = '';
                const clearBtn = document.getElementById('groupSearchClearBtn');
                if (clearBtn) clearBtn.style.display = 'none';
                refreshCurrentGroupDlgView();
                input.focus();
            }
        }

        function renderGroupsTable() {
            const container = document.getElementById('groupsTableBody');
            if (!container) return;

            const groups = window.groupsData || [];
            let members = 0;
            let up = 0;
            let down = 0;
            for (const group of groups) {
                members += Number(group.member_count) || 0;
                up += Number(group.up) || 0;
                down += Number(group.down) || 0;
            }
            const setText = (id, value) => {
                const el = document.getElementById(id);
                if (el) el.textContent = value;
            };
            setText('groupsStatTotal', groups.length);
            setText('groupsStatMembers', members);
            setText('groupsStatUp', size(up));
            setText('groupsStatDown', size(down));
            setText('groupsStatTraffic', size(up + down));

            const query = (document.getElementById('groupsSearchInput')?.value || '').trim();
            const filtered = query
                ? groups.filter(group => calcMatchScore(group.name, query) > 0)
                : groups;

            if (!filtered.length) {
                const message = groups.length === 0
                    ? 'Групп пока нет. Создайте первую группу.'
                    : 'По запросу ничего не найдено.';
                container.innerHTML = `<tr><td colspan="7" class="table-empty">${esc(message)}</td></tr>`;
                return;
            }

            container.innerHTML = filtered.map(group => renderGroupRow(group)).join('');
        }

        async function deleteGroupById(groupId) {
            const group = (window.groupsData || []).find(g => g && g.id === groupId);
            if (!group) return;
            if (!confirm("Удалить группу? Все ключи внутри этой группы также будут безвозвратно удалены.")) return;
            const r = await api("/api/groups/" + encodeURIComponent(groupId), { method: "DELETE" });
            if (r.ok) {
                showToast("Группа и все её ключи удалены");
                if (window.currentViewingGroupId === groupId) {
                    document.getElementById('groupDlg')?.close();
                    window.currentViewingGroupId = null;
                }
                loadClients();
            } else {
                showToast(await r.text(), "error");
            }
        }

        function refreshCurrentGroupDlgView() {
            if (!window.currentViewingGroupId) return;
            const group = (window.groupsData || []).find(g => g.id === window.currentViewingGroupId);
            if (!group) return;
            if (!isGroupInlineEditing) {
                document.getElementById('groupDlgTitle').textContent = group.name || 'Группа';
            }
            const hasToken = group.token_source === 'group' && !!group.token_id;
            const tokenSelect = document.getElementById('groupTokenSelect');
            if (tokenSelect) {
                tokenSelect.innerHTML = vkTokenOptionsHtml(hasToken ? group.token_id : '', 'без токена');
            }
            const groupWorkers = group.workers || 0;
            const workersInput = document.getElementById('groupWorkersInput');
            // The dialog refreshes on every stats tick; do not overwrite a value
            // the user is editing right now.
            if (workersInput && !groupWorkersDirty && document.activeElement !== workersInput) {
                workersInput.value = String(groupWorkers);
            }
            const workersStatusEl = document.getElementById('groupWorkersStatus');
            if (workersStatusEl) {
                workersStatusEl.textContent = groupWorkers >= 3
                    ? ('По умолчанию: ' + groupWorkers)
                    : 'Клиентские настройки';
                workersStatusEl.style.color = groupWorkers >= 3 ? 'var(--primary)' : 'var(--text-muted)';
            }
            const groupClients = (window.clientsData || []).filter(c => c.group_id === window.currentViewingGroupId);
            let sumUp = 0, sumDown = 0, sumSessions = 0;
            for (const c of groupClients) {
                sumUp += (c.up || 0);
                sumDown += (c.down || 0);
                sumSessions += (c.active_sessions || 0);
            }
            const statsEl = document.getElementById('groupDlgStatsSummary');
            if (statsEl) {
                statsEl.textContent = `Участники: ${groupClients.length} · Трафик: ↑ ${size(sumUp)} / ↓ ${size(sumDown)} · Потоки: ${sumSessions}`;
            }

            const container = document.getElementById('groupClientsTableBody');
            if (!container) return;

            if (groupClients.length === 0) {
                container.innerHTML = '<tr><td colspan="5" class="table-empty">В группе пока нет клиентов. Создайте доступ на вкладке «Клиенты» и выберите эту группу.</td></tr>';
                return;
            }

            const query = (document.getElementById('groupSearchInput')?.value || '').trim();
            const matched = query
                ? groupClients.filter(c => calcMatchScore(c.name, query) > 0)
                : groupClients;

            if (!matched.length) {
                container.innerHTML = `<tr><td colspan="5" class="table-empty">По запросу «<b>${esc(query)}</b>» в группе ничего не найдено.</td></tr>`;
                return;
            }

            container.innerHTML = matched.map(c => renderClientRowCompact(c)).join('');
            refreshPresenceBadges();
        }

        async function saveGroupTokenSelection() {
            const groupId = window.currentViewingGroupId;
            if (!groupId) return;
            // Читаем выбор до любых перерисовок: refreshCurrentGroupDlgView
            // сбрасывает селект на текущий токен группы и стёр бы выбор.
            if (!vkTokensLoaded) {
                await ensureVkTokensLoaded(true);
                if (!vkTokensLoaded) {
                    showToast("Реестр токенов не загружен — назначение не изменено", "error");
                    return;
                }
                refreshCurrentGroupDlgView();
                showToast("Реестр токенов загружен, выберите токен ещё раз", "error");
                return;
            }
            const tokenId = (document.getElementById('groupTokenSelect')?.value || '').trim();
            const r = await api("/api/groups/" + encodeURIComponent(groupId), {
                method: "PUT",
                body: JSON.stringify({ vk_token_id: tokenId || null })
            });
            if (r.ok) {
                showToast(tokenId ? "VK-токен группы сохранён" : "VK-токен группы снят");
                await loadClients();
                if (window.currentViewingGroupId) refreshCurrentGroupDlgView();
            } else {
                showToast(await r.text(), "error");
            }
        }

        async function saveGroupWorkers() {
            const groupId = window.currentViewingGroupId;
            if (!groupId) return;
            const workers = parseGroupWorkersInput('groupWorkersInput');
            if (workers === null) return;
            const r = await api("/api/groups/" + encodeURIComponent(groupId), {
                method: "PUT",
                body: JSON.stringify({ workers: workers })
            });
            if (r.ok) {
                groupWorkersDirty = false;
                showToast(workers === 0 ? "Дефолт числа потоков снят" : "Число потоков группы сохранено");
                await loadClients();
                if (window.currentViewingGroupId) refreshCurrentGroupDlgView();
            } else {
                showToast(await r.text(), "error");
            }
        }

        async function openGroupDlg(groupId) {
            window.currentViewingGroupId = groupId;
            groupWorkersDirty = false;
            exitGroupInlineEdit();
            const gSearch = document.getElementById('groupSearchInput');
            if (gSearch) gSearch.value = '';
            const gClear = document.getElementById('groupSearchClearBtn');
            if (gClear) gClear.style.display = 'none';
            await ensureVkTokensLoaded(true);
            refreshCurrentGroupDlgView();
            const inputEl = document.getElementById('groupDlgTitleInput');
            if (inputEl) {
                inputEl.onkeydown = (e) => {
                    if (e.key === 'Enter') toggleGroupInlineEdit();
                    else if (e.key === 'Escape') exitGroupInlineEdit();
                };
            }
            document.getElementById('groupDlg').showModal();
        }

        async function copyClientSubLink(subUuid, btn) {
            if (!subUuid) {
                showToast("У клиента нет ссылки подписки", "error");
                return;
            }
            const url = window.location.origin + '/' + subUuid + '/sub';
            if (await copyToClipboard(url)) {
                if (btn) {
                    btn.style.color = 'var(--primary)';
                    btn.style.borderColor = 'var(--primary)';
                    setTimeout(() => { btn.style.color = ''; btn.style.borderColor = ''; }, 1500);
                }
                showToast("Ссылка подписки скопирована");
            } else {
                showToast("Не удалось скопировать", "error");
            }
        }

        async function deleteCurrentGroup() {
            if (!window.currentViewingGroupId) return;
            await deleteGroupById(window.currentViewingGroupId);
        }
