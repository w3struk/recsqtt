        function calcMatchScore(text, query) {
            if (!text || !query) return 0;
            const t = String(text).trim().toLowerCase();
            const q = String(query).trim().toLowerCase();
            if (!t || !q) return 0;
            if (t === q) return 1000;
            if (t.startsWith(q)) return 500 + Math.max(0, 100 - t.length);
            const words = t.split(/[\s,._\-#№]+|(?<=[^\d\s])(?=\d)|(?<=\d)(?=[^\d\s])/);
            for (const w of words) {
                if (w === q) return 450 + Math.max(0, 100 - w.length);
                if (w.startsWith(q)) return 400 + Math.max(0, 100 - w.length);
            }
            const idx = t.indexOf(q);
            if (idx !== -1) return 200 + Math.max(0, 100 - idx);
            return 0;
        }

        let clientStatusFilter = 'all';
        let clientGroupFilterValue = '';

        function filterClients(key) {
            clientStatusFilter = key || 'all';
            document.querySelectorAll('.filter-pill[data-filter]').forEach(btn => {
                btn.classList.toggle('active', btn.getAttribute('data-filter') === clientStatusFilter);
            });
            renderMainClientsTable();
        }

        function handleClientGroupFilter(value) {
            clientGroupFilterValue = value || '';
            renderMainClientsTable();
        }

        function handleMainSearch(val) {
            const clearBtn = document.getElementById('mainSearchClearBtn');
            if (clearBtn) clearBtn.style.display = val.trim() ? 'block' : 'none';
            renderMainClientsTable();
        }

        function clearMainSearch() {
            const input = document.getElementById('mainSearchInput');
            if (input) {
                input.value = '';
                const clearBtn = document.getElementById('mainSearchClearBtn');
                if (clearBtn) clearBtn.style.display = 'none';
                renderMainClientsTable();
                input.focus();
            }
        }

        function clientGroupName(client) {
            const groupId = (client && client.group_id) || '';
            if (!groupId) return '';
            const group = (window.groupsData || []).find(g => g && g.id === groupId);
            return group ? (group.name || '') : '';
        }

        function updateClientGroupFilterOptions() {
            const select = document.getElementById('clientGroupFilter');
            if (!select) return;
            if (document.activeElement === select) return;
            const previous = clientGroupFilterValue;
            const options = ['<option value="">Все группы</option>'];
            for (const group of (window.groupsData || [])) {
                options.push(`<option value="${esc(group.id)}">${esc(group.name || 'Без названия')}</option>`);
            }
            options.push('<option value="__none__">Без группы</option>');
            select.innerHTML = options.join('');
            const valid = previous === '' || previous === '__none__'
                || (window.groupsData || []).some(g => g && g.id === previous);
            clientGroupFilterValue = valid ? previous : '';
            select.value = clientGroupFilterValue;
        }

        function clientMatchesSearch(client, query) {
            if (!query) return true;
            const group = clientGroupName(client);
            return calcMatchScore(client.name, query) > 0
                || calcMatchScore(client.telegram_id, query) > 0
                || (group ? calcMatchScore(group, query) > 0 : false);
        }

        function renderMainClientsTable() {
            const container = document.getElementById('clientsTableBody');
            if (!container) return;

            const all = window.clientsData || [];
            const statuses = { active: 0, expiring: 0, expired: 0, disabled: 0 };
            let online = 0;
            for (const client of all) {
                const status = clientStatus(client);
                statuses[status.key] = (statuses[status.key] || 0) + 1;
                if ((Number(client.active_sessions) || 0) > 0) online++;
            }

            const setText = (id, value) => {
                const el = document.getElementById(id);
                if (el) el.textContent = value;
            };
            const inactive = statuses.disabled + statuses.expired;
            setText('clientsStatTotal', all.length);
            setText('clientsStatOnline', online);
            setText('clientsStatActive', statuses.active);
            setText('clientsStatExpiring', statuses.expiring);
            setText('clientsStatDisabled', inactive);
            setText('clientsFilterCountAll', all.length);
            setText('clientsFilterCountOnline', online);
            setText('clientsFilterCountActive', statuses.active);
            setText('clientsFilterCountExpiring', statuses.expiring);
            setText('clientsFilterCountDisabled', inactive);
            setText('clientsPageSub', `${all.length} ${pluralRu(all.length, 'клиент', 'клиента', 'клиентов')} · ${online} в сети · ${statuses.expiring} истекают на этой неделе`);

            updateClientGroupFilterOptions();

            const query = (document.getElementById('mainSearchInput')?.value || '').trim();
            const filtered = all.filter(client => {
                const status = clientStatus(client).key;
                if (clientStatusFilter === 'online') {
                    if ((Number(client.active_sessions) || 0) <= 0) return false;
                } else if (clientStatusFilter === 'disabled') {
                    if (status !== 'disabled' && status !== 'expired') return false;
                } else if (clientStatusFilter !== 'all' && status !== clientStatusFilter) {
                    return false;
                }
                if (clientGroupFilterValue === '__none__') {
                    if (client.group_id) return false;
                } else if (clientGroupFilterValue && client.group_id !== clientGroupFilterValue) {
                    return false;
                }
                return clientMatchesSearch(client, query);
            });

            if (!filtered.length) {
                const message = all.length === 0
                    ? 'Клиентов ещё нет. Создайте первого клиента.'
                    : 'По выбранным фильтрам ничего не найдено.';
                container.innerHTML = `<tr><td colspan="7" class="table-empty">${esc(message)}</td></tr>`;
                refreshPresenceBadges();
                return;
            }

            container.innerHTML = filtered.map(client => renderClientRow(client)).join('');
            refreshPresenceBadges();
        }

        async function toggleClientRow(password) {
            const client = (window.clientsData || []).find(c => c.password === password);
            if (!client) return;
            const r = await api('/api/clients/' + encodeURIComponent(password) + '/toggle', { method: 'POST' });
            if (r.ok) {
                showToast('Статус изменён');
                loadClients();
            } else {
                showToast(await r.text(), 'error');
            }
        }

        async function deleteClientRow(password) {
            const client = (window.clientsData || []).find(c => c.password === password);
            if (!client) return;
            if (!confirm(`Удалить доступ «${client.name || password}»?`)) return;
            const r = await api('/api/clients/' + encodeURIComponent(password), { method: 'DELETE' });
            if (r.ok) {
                showToast('Доступ удалён');
                loadClients();
            } else {
                showToast(await r.text(), 'error');
            }
        }

        let clientsInFlight = false;
        async function loadClients() {
            if (clientsInFlight) return;
            clientsInFlight = true;
            try {
                const [rC, rG] = await Promise.all([api('/api/clients'), api('/api/groups')]);
                if (!rC.ok) return;
                const a = await rC.json() || [];
                window.clientsData = a;
                updatePresenceClock(a);
                if (a.length > 0 && a[0].peer_port) {
                    window.serverDefaultPeerPort = a[0].peer_port;
                }
                if (rG && rG.ok) {
                    window.groupsData = await rG.json() || [];
                }

                renderMainClientsTable();
                if (typeof renderGroupsTable === 'function') {
                    renderGroupsTable();
                }

                if (window.currentViewingGroupId) {
                    refreshCurrentGroupDlgView();
                }
                refreshPresenceBadges();
            } catch (e) {
            } finally {
                clientsInFlight = false;
            }
        }
