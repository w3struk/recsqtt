        function pluralRu(count, one, few, many) {
            const n = Math.abs(Number(count) || 0) % 100;
            const n1 = n % 10;
            if (n > 10 && n < 20) return many;
            if (n1 === 1) return one;
            if (n1 >= 2 && n1 <= 4) return few;
            return many;
        }

        function clientInitials(name) {
            const parts = String(name || '').trim().split(/\s+/).filter(Boolean);
            if (!parts.length) return '?';
            const first = parts[0].charAt(0) || '';
            const second = parts.length > 1 ? (parts[1].charAt(0) || '') : '';
            return (first + second).toUpperCase() || '?';
        }

        function clientStatus(c) {
            const now = Date.now();
            const expires = Number(c && c.expires) || 0;
            const expired = expires > 0 && expires * 1000 < now;
            const disabled = !expired && !(c && c.active);
            const expiring = !expired && !disabled && expires > 0
                && expires * 1000 - now <= 7 * 86400000;
            if (expired) return { key: 'expired', label: 'Истёк', cls: 'is-expired' };
            if (disabled) return { key: 'disabled', label: 'Отключён', cls: 'is-disabled' };
            if (expiring) return { key: 'expiring', label: 'Истекает', cls: 'is-expiring' };
            return { key: 'active', label: 'Активен', cls: 'is-active' };
        }

        function expiryView(expires) {
            const value = Number(expires) || 0;
            if (!value) return { date: '—', sub: 'бессрочно', cls: '' };
            const now = Date.now();
            const at = value * 1000;
            const days = Math.ceil((at - now) / 86400000);
            const date = new Date(at).toLocaleDateString('ru-RU');
            if (at < now) {
                return { date, sub: Math.abs(days) + ' дн. назад', cls: 'is-past' };
            }
            if (days <= 7) {
                return { date, sub: days <= 0 ? 'сегодня' : days + ' дн.', cls: 'is-soon' };
            }
            return { date, sub: days + ' дн.', cls: '' };
        }

        function activityView(c) {
            const sessions = Number(c && c.active_sessions) || 0;
            const last = Number(c && c.last_online) || 0;
            const online = sessions > 0;
            const badge = `<span class="status-badge presence-online" data-presence="badge" data-last-online="${last}"${online ? '' : ' style="display:none;"'}>в сети</span>`;
            let lastText = '';
            if (!online) {
                const lastLabel = last > 0 ? formatPresenceTime(last) : 'нет данных';
                lastText = `<span class="activity-last" title="${esc(lastLabel)}">${esc(lastLabel)}</span>`;
            }
            return `<div class="activity-cell">${badge}${lastText}<small>${sessions} ${pluralRu(sessions, 'сессия', 'сессии', 'сессий')}</small></div>`;
        }

        function groupChip(c) {
            const groupId = (c && c.group_id) || '';
            if (!groupId) return '<span class="group-chip is-empty">Без группы</span>';
            const group = (window.groupsData || []).find(g => g && g.id === groupId);
            const name = group ? (group.name || 'Без названия') : 'Группа';
            return `<span class="group-chip" title="${esc(name)}" onclick="event.stopPropagation(); openGroupDlg('${esc(groupId)}')">${esc(name)}</span>`;
        }

        function clientActionButtons(c, compact) {
            const password = esc(c.password || '');
            const link = c.link ? `
                <button type="button" class="icon-btn" title="Копировать ссылку" aria-label="Копировать ссылку" onclick="event.stopPropagation(); copyHubClientLink('${password}', this)">
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2"></rect><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path></svg>
                </button>
                <button type="button" class="icon-btn" title="QR-код" aria-label="QR-код" onclick="event.stopPropagation(); openQrModalForClient('${password}')">
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="3" width="7" height="7"></rect><rect x="14" y="3" width="7" height="7"></rect><rect x="14" y="14" width="7" height="7"></rect><rect x="3" y="14" width="7" height="7"></rect></svg>
                </button>` : '';
            const sub = c.sub_uuid && (c.has_group_vk_token || (c.token_source && c.token_source !== 'none')) ? `
                <button type="button" class="icon-btn" title="Скопировать ссылку подписки" aria-label="Скопировать ссылку подписки" onclick="event.stopPropagation(); copyClientSubLink('${esc(c.sub_uuid)}', this)">
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M10 13a5 5 0 0 0 7.07 0l2-2a5 5 0 0 0-7.07-7.07l-1.1 1.1"></path><path d="M14 11a5 5 0 0 0-7.07 0l-2 2a5 5 0 0 0 7.07 7.07l1.1-1.1"></path></svg>
                </button>` : '';
            const toggleTitle = c.active ? 'Выключить' : 'Включить';
            const remove = compact ? '' : `
                <button type="button" class="icon-btn" title="${toggleTitle}" aria-label="${toggleTitle}" onclick="event.stopPropagation(); toggleClientRow('${password}')">
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18.36 6.64a9 9 0 1 1-12.73 0"></path><line x1="12" y1="2" x2="12" y2="12"></line></svg>
                </button>
                <button type="button" class="icon-btn danger" title="Удалить" aria-label="Удалить" onclick="event.stopPropagation(); deleteClientRow('${password}')">
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"></polyline><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"></path></svg>
                </button>`;
            return `${link}${sub}
                <button type="button" class="icon-btn" title="Редактировать" aria-label="Редактировать" onclick="event.stopPropagation(); openEditClientDlgByPassword('${password}')">
                    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"></path><path d="M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z"></path></svg>
                </button>${remove}`;
        }

        function clientCell(c, compact) {
            const sizeClass = compact ? ' style="width:32px;height:32px;font-size:10.5px;"' : '';
            const linkError = (!c.link && c.link_error)
                ? `<span class="cell-sub is-danger" title="${esc(c.link_error)}">ссылка недоступна</span>`
                : '';
            return `<div class="client-cell"><div class="client-avatar"${sizeClass}>${esc(clientInitials(c.name))}</div><div style="min-width:0"><div class="client-name" title="${esc(c.name || 'Клиент')}">${esc(c.name || 'Клиент')}</div><div class="client-pass">@${esc(c.password || '')}</div>${linkError}</div></div>`;
        }

        function clientStatusBadge(c) {
            const st = clientStatus(c);
            return `<span class="status-badge ${st.cls}">${st.label}</span>`;
        }

        function trafficCell(c) {
            return `<div class="traffic-cell"><span class="up">↑ ${size(c.up)}</span><span class="down">↓ ${size(c.down)}</span></div>`;
        }

        function renderClientRow(c) {
            const expiry = expiryView(c.expires);
            return `
            <tr onclick="openEditClientDlgByPassword('${esc(c.password || '')}')">
                <td data-label="Клиент">${clientCell(c)}</td>
                <td data-label="Группа">${groupChip(c)}</td>
                <td data-label="Статус">${clientStatusBadge(c)}</td>
                <td data-label="Трафик">${trafficCell(c)}</td>
                <td data-label="Срок"><div class="expiry-cell ${expiry.cls}">${expiry.date}<small>${expiry.sub}</small></div></td>
                <td data-label="Активность">${activityView(c)}</td>
                <td data-label="Действия"><div class="row-actions">${clientActionButtons(c, false)}</div></td>
            </tr>`;
        }

        function renderClientRowCompact(c) {
            const expiry = expiryView(c.expires);
            return `
            <tr onclick="openEditClientDlgByPassword('${esc(c.password || '')}')">
                <td data-label="Клиент">${clientCell(c, true)}</td>
                <td data-label="Трафик">${trafficCell(c)}</td>
                <td data-label="Срок"><div class="expiry-cell ${expiry.cls}">${expiry.date}<small>${expiry.sub}</small></div></td>
                <td data-label="Статус">${clientStatusBadge(c)}</td>
                <td data-label="Действия"><div class="row-actions">${clientActionButtons(c, true)}</div></td>
            </tr>`;
        }

        function groupTokenView(g) {
            const hasToken = g && g.token_source === 'group' && g.token_id;
            if (!hasToken) {
                return '<span class="cell-main is-danger">не назначен</span><span class="cell-sub">нужен для подписки</span>';
            }
            const owner = g.token_user_id ? 'VK uid ' + g.token_user_id : 'VK-токен';
            return `<span class="cell-main">${esc(owner)}</span><span class="cell-sub">токен группы</span>`;
        }

        function renderGroupRow(g) {
            const up = Number(g.up) || 0;
            const down = Number(g.down) || 0;
            const members = Number(g.member_count) || 0;
            const workers = Number(g.workers) || 0;
            const workersView = workers >= 3
                ? `<span class="cell-main">${workers}</span><span class="cell-sub">по умолчанию</span>`
                : '<span class="cell-main">клиентские</span><span class="cell-sub">без дефолта</span>';
            return `
            <tr onclick="openGroupDlg('${esc(g.id)}')">
                <td data-label="Название"><span class="group-chip">${esc(g.name || 'Без названия')}</span></td>
                <td data-label="Участники"><span class="cell-main">${members}</span><span class="cell-sub">${pluralRu(members, 'клиент', 'клиента', 'клиентов')}</span></td>
                <td data-label="Трафик"><div class="traffic-cell"><span class="up">↑ ${size(up)}</span><span class="down">↓ ${size(down)}</span></div></td>
                <td data-label="Всего"><span class="cell-main">${size(up + down)}</span></td>
                <td data-label="Потоки">${workersView}</td>
                <td data-label="VK-токен">${groupTokenView(g)}</td>
                <td data-label="Действия"><div class="row-actions">
                    <button type="button" class="icon-btn" title="Открыть группу" aria-label="Открыть группу" onclick="event.stopPropagation(); openGroupDlg('${esc(g.id)}')">
                        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"></path><circle cx="12" cy="12" r="3"></circle></svg>
                    </button>
                    <button type="button" class="icon-btn danger" title="Удалить группу" aria-label="Удалить группу" onclick="event.stopPropagation(); deleteGroupById('${esc(g.id)}')">
                        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"></polyline><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"></path></svg>
                    </button>
                </div></td>
            </tr>`;
        }
