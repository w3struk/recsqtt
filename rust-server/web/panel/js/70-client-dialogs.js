        async function openNewClientDlg(groupId = null) {
            const targetGid = groupId || '';
            const groups = window.groupsData || [];
            const targetGroup = targetGid ? groups.find(g => g.id === targetGid) : null;
            if (targetGid && !targetGroup) {
                showToast("Группа не найдена, обновите список и попробуйте снова", "error");
                return;
            }
            const scopeClients = (window.clientsData || []).filter(c => (c.group_id || '') === targetGid);
            document.getElementById('cname').value = generateUniqueClientName(scopeClients.map(c => c.name));
            document.getElementById('days').value = '30';
            const workersInput = document.getElementById('new_workers');
            if (workersInput) workersInput.value = '0';
            const groupSelect = document.getElementById('new_group');
            if (groupSelect) {
                groupSelect.innerHTML = '<option value="">Без группы</option>' + groups.map(g =>
                    `<option value="${esc(g.id)}">${esc(g.name || 'Без названия')}</option>`
                ).join('');
                groupSelect.value = targetGroup ? targetGid : '';
            }
            await ensureVkTokensLoaded(true);
            const tokenSelect = document.getElementById('newClientTokenSelect');
            if (tokenSelect) {
                tokenSelect.innerHTML = vkTokenOptionsHtml('', 'наследовать от группы');
            }
            updateNewClientTokenHint();
            document.getElementById('newDlg').showModal();
        }

        function updateNewClientTokenHint() {
            const hint = document.getElementById('newClientTokenHint');
            if (!hint) return;
            const selected = (document.getElementById('newClientTokenSelect')?.value || '').trim();
            const groupId = document.getElementById('new_group')?.value || '';
            const group = groupId
                ? (window.groupsData || []).find(g => g.id === groupId)
                : null;
            if (selected) {
                hint.textContent = 'Будет назначен токен: ' + vkTokenDisplay(selected) + '.';
            } else if (group && group.has_group_vk_token) {
                hint.textContent = 'Наследование: ' + (group.token_user_id ? 'VK uid ' + group.token_user_id : 'токен группы')
                    + (group.token_preview ? ' · ' + group.token_preview : '') + '.';
            } else {
                hint.textContent = 'Без токена группы создание невозможно: выберите токен из реестра или задайте токен группы.';
            }
        }

        async function createClient() {
            const btn = document.getElementById('createBtn');
            btn.textContent = 'Создание...'; btn.disabled = true;

            try {
                const targetGid = document.getElementById('new_group')?.value || "";
                const targetGroup = targetGid
                    ? (window.groupsData || []).find(g => g.id === targetGid)
                    : null;
                const selectedTokenId = (document.getElementById('newClientTokenSelect')?.value || '').trim();
                const hasGroupToken = !!(targetGroup && targetGroup.has_group_vk_token);
                if (!selectedTokenId && !hasGroupToken) {
                    showToast("Сначала задайте VK-токен: выберите токен из реестра или задайте токен группы", "error");
                    return;
                }
                let name = document.getElementById('cname').value.trim();
                if (!name) {
                    const scopeClients = (window.clientsData || []).filter(c => (c.group_id || '') === targetGid);
                    name = generateUniqueClientName(scopeClients.map(c => c.name));
                }
                const workersVal = parseInt(document.getElementById('new_workers')?.value || '0', 10) || 0;
                const payload = {
                    name: name,
                    group_id: targetGid,
                    days: +document.getElementById('days').value,
                    workers: workersVal
                };
                if (selectedTokenId) payload.vk_token_id = selectedTokenId;
                let r = await api("/api/clients", {
                    method: "POST",
                    body: JSON.stringify(payload)
                });

                if(!r.ok) { showToast(await r.text(), "error"); } else {
                    document.getElementById('newDlg').close();
                    showToast("Ключ успешно создан");
                    loadClients();
                }
            } finally { btn.textContent = 'Создать'; btn.disabled = false; }
        }

        let activeClient = null;

        async function openEditClientDlg(c) {
            activeClient = c;

            document.getElementById('edit_name').value = c.name || '';
            const groupSelect = document.getElementById('edit_group');
            if (groupSelect) {
                groupSelect.innerHTML = '<option value="">Без группы</option>' + (window.groupsData || []).map(g =>
                    `<option value="${esc(g.id)}">${esc(g.name || 'Без названия')}</option>`
                ).join('');
                groupSelect.value = c.group_id || "";
            }

            await ensureVkTokensLoaded(true);
            const tokenSelect = document.getElementById('editClientTokenSelect');
            if (tokenSelect) {
                const selected = c.token_source === 'client' ? (c.token_id || '') : '';
                tokenSelect.innerHTML = vkTokenOptionsHtml(selected, 'наследовать от группы');
            }
            updateEditClientTokenHint();
            document.getElementById('edit_pass').value = c.password || '';

            let remainingDays = 0;
            if (c.expires) {
                remainingDays = Math.max(0, Math.ceil((c.expires * 1000 - Date.now()) / 86400000));
            }
            document.getElementById('edit_days').value = c.expires ? remainingDays : 0;

            const editWorkers = document.getElementById('edit_workers');
            if (editWorkers) {
                editWorkers.value = c.workers || 0;
            }

            document.getElementById('edit_ip_info').textContent = c.ip || '—';
            document.getElementById('edit_traffic_info').textContent = `↑ ${size(c.up)} / ↓ ${size(c.down)}`;
            const linkErrorEl = document.getElementById('edit_link_error');
            if (linkErrorEl) {
                linkErrorEl.textContent = c.link_error || '';
                linkErrorEl.style.display = c.link_error ? 'block' : 'none';
            }
            const qrBtn = document.getElementById('edit_qrBtn');
            if (qrBtn) qrBtn.disabled = !c.link;

            document.getElementById('edit_statusBtn').innerHTML = c.active ? 'Выкл' : 'Вкл';

            document.getElementById('editDlg').showModal();
        }

        function updateEditClientTokenHint() {
            const hint = document.getElementById('editClientTokenHint');
            if (!hint) return;
            if (!vkTokensLoaded) {
                hint.textContent = 'Реестр токенов не загружен: назначение клиента не изменится при сохранении.';
                return;
            }
            const selected = (document.getElementById('editClientTokenSelect')?.value || '').trim();
            const groupId = document.getElementById('edit_group')?.value || '';
            const group = groupId
                ? (window.groupsData || []).find(g => g.id === groupId)
                : null;
            if (selected) {
                hint.textContent = 'Клиентский токен: ' + vkTokenDisplay(selected) + ' (важнее группового).';
            } else if (group && group.has_group_vk_token) {
                hint.textContent = 'Наследование: ' + (group.token_user_id ? 'VK uid ' + group.token_user_id : 'токен группы')
                    + (group.token_preview ? ' · ' + group.token_preview : '') + '.';
            } else {
                hint.textContent = 'Наследование: у группы нет токена — ссылка не будет создана.';
            }
        }

        async function copyPasswordText() {
            let val = document.getElementById('edit_pass').value;
            if (await copyToClipboard(val)) {
                showToast("Пароль скопирован");
            } else {
                showToast("Не удалось скопировать", "error");
            }
        }

        async function executeToggle() {
            if (!activeClient) return;
            let r = await api("/api/clients/" + encodeURIComponent(activeClient.password) + "/toggle", {method: "POST"});
            if (r.ok) {
                showToast("Статус изменен");
                document.getElementById('editDlg').close();
                loadClients();
            }
        }

        async function executeUnbind() {
            if (!activeClient) return;
            let r = await api("/api/clients/" + encodeURIComponent(activeClient.password) + "/unbind", {method: "POST"});
            if (r.ok) {
                showToast("Привязка сброшена");
                document.getElementById('editDlg').close();
                loadClients();
            }
        }

        async function executeDelete() {
            if (!activeClient) return;
            let r = await api("/api/clients/" + encodeURIComponent(activeClient.password), {method: "DELETE"});
            if (r.ok) {
                showToast("Доступ удален");
                document.getElementById('editDlg').close();
                loadClients();
            }
        }

        async function saveClientChanges() {
            if (!activeClient) return;
            const btn = document.getElementById('edit_saveBtn');
            btn.textContent = 'Сохранение...'; btn.disabled = true;

            try {
                const targetGid = document.getElementById('edit_group') ? document.getElementById('edit_group').value : "";
                let name = document.getElementById('edit_name').value.trim();
                if (!name) {
                    const scopeClients = (window.clientsData || []).filter(c => (c.group_id || '') === targetGid && c.password !== activeClient.password);
                    name = generateUniqueClientName(scopeClients.map(c => c.name));
                }
                const selectedTokenId = (document.getElementById('editClientTokenSelect')?.value || '').trim();
                const payload = {
                    name: name,
                    group_id: targetGid,
                    days: +document.getElementById('edit_days').value,
                    peer_port: activeClient.peer_port || window.serverDefaultPeerPort || 46000,
                    local_port: activeClient.local_port || 0,
                    workers: parseInt(document.getElementById('edit_workers')?.value || '0', 10) || 0
                };
                // Не снимаем назначение, если реестр не загрузился: селект пуст,
                // и null стёр бы токен при правке несвязанного поля.
                if (vkTokensLoaded) payload.vk_token_id = selectedTokenId || null;
                let r = await api("/api/clients/" + encodeURIComponent(activeClient.password), {
                    method: "POST",
                    body: JSON.stringify(payload)
                });

                if(!r.ok) {
                    showToast(await r.text(), "error");
                } else {
                    const data = await r.json().catch(() => ({}));
                    if (data.link_error) {
                        const linkErrorEl = document.getElementById('edit_link_error');
                        if (linkErrorEl) {
                            linkErrorEl.textContent = data.link_error;
                            linkErrorEl.style.display = 'block';
                        }
                        showToast(data.link_error, "error");
                        loadClients();
                    } else {
                        showToast("Изменения сохранены");
                        document.getElementById('editDlg').close();
                        loadClients();
                    }
                }
            } finally { btn.textContent = 'Сохранить'; btn.disabled = false; }
        }

