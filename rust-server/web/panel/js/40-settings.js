        let savedDnsProvider = 'cloudflare';
        let savedManualDns = '';
        let savedAutoRestartInterval = 0;

        function syncDnsControls() {
            const provider = document.getElementById('dns_provider')?.value;
            document.getElementById('dns_selection')?.classList.toggle('is-custom', provider === 'custom');
        }

        function updateSettingsDirtyState() {
            const dnsProvider = document.getElementById('dns_provider')?.value ?? '';
            const manualDns = document.getElementById('dns_manual')?.value ?? '';
            const autoRestartInterval = Number(document.getElementById('auto_restart_interval')?.value ?? 0);
            const dnsButton = document.getElementById('saveDnsBtn');
            const autoRestartButton = document.getElementById('saveAutoRestartIntervalBtn');
            if (dnsButton && !dnsButton.classList.contains('saving')) {
                dnsButton.disabled = dnsProvider === savedDnsProvider
                    && (dnsProvider !== 'custom' || manualDns === savedManualDns);
            }
            if (autoRestartButton && !autoRestartButton.classList.contains('saving')) {
                autoRestartButton.disabled = autoRestartInterval === savedAutoRestartInterval;
            }
        }

        async function loadSettings() {
            let r = await api("/api/settings"); if(!r.ok) return; let x = await r.json();
            const dnsSelect = document.getElementById('dns_provider');
            const providerOptions = new Set(Array.from(dnsSelect?.options ?? []).map(option => option.value));
            savedDnsProvider = providerOptions.has(x.dns_provider) ? x.dns_provider : 'custom';
            savedManualDns = [x.dns_primary, x.dns_secondary].filter(Boolean).join(',');
            savedAutoRestartInterval = [0, 12, 24, 48, 72].includes(Number(x.auto_restart_interval_hours))
                ? Number(x.auto_restart_interval_hours)
                : 0;
            dnsSelect.value = savedDnsProvider;
            document.getElementById('dns_manual').value = savedManualDns;
            document.getElementById('auto_restart_interval').value = String(savedAutoRestartInterval);
            syncDnsControls();
            updateSettingsDirtyState();
            loadLocalProxy();
        }
