(() => {
  const $ = selector => document.querySelector(selector);
  const setText = (selector, value) => { const node = $(selector); if (node && value != null) node.textContent = value; };
  const alertError = message => {
    const node = $('#formError') || $('#toast');
    if (node) { node.textContent = message; if(node.id==='toast')node.classList.add('show'); }
  };
  const show = (selector, text) => { const node=$(selector); if(node)node.textContent=text; };
  const routeFor = role => role === 'PlatformOwner' ? 'platform.html' : role === 'CompanyAdmin' || role === 'Administrator' ? 'company.html' : 'index.html';
  const signOut = async event => {
    event.preventDefault();
    event.stopPropagation();
    try {
      if (window.daylight?.signout) { await window.daylight.signout(); return; }
    } catch (error) { console.error('Sign out failed:', error); }
    location.replace('login.html');
  };
  const wireSignOut = () => document.querySelectorAll('[data-signout]').forEach(button => button.addEventListener('click', signOut));
  const run = async () => {
    wireSignOut();
    if (!window.daylight) return;
    const file = location.pathname.split(/[\\/]/).pop();
    if (file === 'login.html') {
      const form = $('#loginForm');
      form?.addEventListener('submit', async event => {
        event.preventDefault(); event.stopImmediatePropagation();
        try {
          const result=await window.daylight.login({ email: $('#email').value.trim(), password: $('#password').value });
          location.href = routeFor(result.user.role);
        } catch (error) { alertError(error.message); }
      }, true);
      const demo = $('#demoBtn');
      demo?.addEventListener('click', async event => {
        event.preventDefault(); event.stopImmediatePropagation();
        try {
          const result=await window.daylight.login({ email: 'jordan.davis@daylight.example', password: 'DemoPass123!' });
          location.href = routeFor(result.user.role);
        } catch (error) { alertError(error.message); }
      }, true);
      return;
    }
    if (file === 'register.html') {
      $('#companySignup')?.addEventListener('submit',async event=>{
        event.preventDefault();event.stopImmediatePropagation();show('#signupError','Creating your company…');
        try {
          await window.daylight.signup({company_name:$('#companyName').value.trim(),full_name:$('#fullName').value.trim(),email:$('#email').value.trim(),password:$('#password').value});
          const result=await window.daylight.login({email:$('#email').value.trim(),password:$('#password').value});
          location.href=routeFor(result.user.role);
        } catch(error) { show('#signupError',error.message); }
      },true);
      return;
    }
    const session = await window.daylight.session();
    if (!session) { location.replace('login.html'); return; }
    if (file === 'index.html' && routeFor(session.role) !== 'index.html') { location.replace(routeFor(session.role)); return; }
    if ((file === 'company.html' && !['CompanyAdmin','Administrator'].includes(session.role)) || (file === 'platform.html' && session.role !== 'PlatformOwner')) { location.replace(routeFor(session.role)); return; }
    setText('.profile strong', session.full_name);
    setText('.profile small', session.job_title || session.role);
    document.querySelectorAll('.avatar').forEach(node => { node.textContent = session.full_name.split(/\s+/).map(x => x[0]).slice(0, 2).join('').toUpperCase(); });

    const today = new Date().toISOString().slice(0, 10);
    if (file !== 'company.html' && file !== 'platform.html' && file !== 'app-usage.html') {
      const nav=$('.nav');
      if(nav && !nav.querySelector('[data-app-usage]')) { const a=document.createElement('a');a.href='app-usage.html';a.textContent='App usage & privacy';a.dataset.appUsage='';nav.append(a); }
    }
    if (file === 'company.html') {
      show('#companyUser',session.full_name);show('#companyAvatar',session.full_name.split(/\s+/).map(x=>x[0]).slice(0,2).join('').toUpperCase());
      const loadCompany=async()=>{
        try {
          const [company,members]=await Promise.all([window.daylight.request('/v1/company/summary'),window.daylight.request('/v1/company/members')]);
          show('#companyTitle',company.name);show('#subscriptionStatus',company.subscription_status==='trialing'?'14-day trial':company.subscription_status);show('#trialEnds',company.trial_ends_at?`Trial ends ${new Date(company.trial_ends_at).toLocaleDateString()}`:'');show('#seatCount',`${company.seats_used} / ${company.seat_limit}`);show('#memberCount',members.length);
          const rows=$('#memberRows');if(rows)rows.innerHTML=members.map(m=>`<tr><td>${escapeHtml(m.full_name)}</td><td>${escapeHtml(m.email)}</td><td>${escapeHtml(m.role)}</td></tr>`).join('')||'<tr><td colspan="3">No team members yet.</td></tr>';
        } catch(error) { show('#billingMessage',error.message); }
      };
      const loadDbConfig=async()=>{
        const msg=$('#dbMessage'); if(msg){msg.textContent=''; msg.className='muted';}
        try{
          const db=await window.daylight.request('/v1/company/database');
          const mode=db.mode||'shared';
          show('#dbMode',mode==='external_active'?'External (active)':mode==='pending'?'Configured (pending)':mode==='error'?'Error':mode==='disabled'?'Disabled':'Shared');
          const parts=[]; if(db.host) parts.push(`host ${db.host}`); if(db.database) parts.push(`db ${db.database}`); if(db.username) parts.push(`user ${db.username}`);
          const detail = parts.length ? `Masked connection: ${parts.join(' · ')}` : 'No external database configured. Using shared database.';
          const extra=[]; if(db.last_tested_at) extra.push(`tested ${new Date(db.last_tested_at).toLocaleString()}`); if(db.last_error) extra.push(`last error: ${db.last_error}`);
          show('#dbDetails', [detail].concat(extra).join(' · '));
          if(db.note) show('#dbNote', db.note);
        }catch(error){ show('#dbDetails','Could not load database configuration.'); if(msg){msg.textContent=error.message; msg.className='error';} }
      };
      $('#checkoutButton')?.addEventListener('click',async()=>{try{await window.daylight.checkout();}catch(error){show('#billingMessage',error.message)} });
      $('#redeemForm')?.addEventListener('submit',async event=>{event.preventDefault();try{await window.daylight.request('/v1/licenses/redeem','POST',{license_key:$('#licenseKey').value.trim()});show('#billingMessage','License activated successfully.');loadCompany()}catch(error){show('#billingMessage',error.message)} });
      $('#showAddMember')?.addEventListener('click',()=>{const form=$('#memberForm');form.style.display=form.style.display==='none'?'grid':'none'});
      $('#memberForm')?.addEventListener('submit',async event=>{event.preventDefault();try{await window.daylight.request('/v1/company/members','POST',{full_name:$('#memberName').value.trim(),email:$('#memberEmail').value.trim(),password:$('#memberPassword').value,role:$('#memberRole').value});event.target.reset();show('#memberError','');loadCompany()}catch(error){show('#memberError',error.message)} });
      $('#dbTestBtn')?.addEventListener('click',async()=>{const url=$('#dbUrl')?.value?.trim(); const msg=$('#dbMessage'); if(!url){ if(msg){msg.textContent='Enter a Postgres database URL to test.'; msg.className='error';} return; } if(msg){msg.textContent='Testing connection…'; msg.className='muted';} try{const r=await window.daylight.request('/v1/company/database/test','POST',{database_url:url}); if(msg){msg.textContent=r.message||'Connection successful.'; msg.className='success';} await loadDbConfig();}catch(error){ if(msg){msg.textContent=error.message; msg.className='error';} }});
      $('#dbSaveBtn')?.addEventListener('click',async()=>{const input=$('#dbUrl'); const url=input?.value?.trim(); const msg=$('#dbMessage'); if(!url){ if(msg){msg.textContent='Enter a Postgres database URL to save.'; msg.className='error';} return; } if(msg){msg.textContent='Testing and saving (encrypted)…'; msg.className='muted';} try{const r=await window.daylight.request('/v1/company/database','PUT',{database_url:url}); if(input) input.value=''; if(msg){msg.textContent=r.message||'Saved.'; msg.className='success';} await loadDbConfig();}catch(error){ if(msg){msg.textContent=error.message; msg.className='error';} }});
      $('#dbRemoveBtn')?.addEventListener('click',async()=>{const msg=$('#dbMessage'); if(!confirm('Remove external database configuration and use the shared database?')) return; if(msg){msg.textContent='Removing configuration…'; msg.className='muted';} try{const r=await window.daylight.request('/v1/company/database','DELETE'); if($('#dbUrl')) $('#dbUrl').value=''; if(msg){msg.textContent=r.message||'Configuration removed.'; msg.className='success';} await loadDbConfig();}catch(error){ if(msg){msg.textContent=error.message; msg.className='error';} }});
      $('#dbRefreshBtn')?.addEventListener('click',loadDbConfig);
      await Promise.all([loadCompany(), loadDbConfig()]);return;
    }
    if (file === 'platform.html') {
      show('#platformUser',session.full_name);
      const loadCompanies=async()=>{try{const companies=await window.daylight.request('/v1/platform/companies');const rows=$('#companyRows');rows.innerHTML=companies.map(c=>`<tr><td>${escapeHtml(c.name)}</td><td><span class="status">${escapeHtml(c.subscription_status)}</span></td><td>${c.seats_used}</td><td>${c.trial_ends_at?new Date(c.trial_ends_at).toLocaleDateString():'—'}</td></tr>`).join('')||'<tr><td colspan="4">No companies yet.</td></tr>'}catch(error){show('#companyRows',error.message)}};
      $('#licenseForm')?.addEventListener('submit',async event=>{event.preventDefault();show('#licenseError','');try{const validDays=$('#licenseDays').value;const result=await window.daylight.request('/v1/licenses/issue','POST',{seat_limit:Number($('#licenseSeats').value),valid_days:validDays?Number(validDays):null});show('#licenseResult',`Copy this key now: ${result.license_key} · ${result.seat_limit} seats${result.expires_at?` · expires ${new Date(result.expires_at).toLocaleDateString()}`:''}`)}catch(error){show('#licenseError',error.message)}});
      await loadCompanies();return;
    }
    if(file==='app-usage.html') {
      show('#usageName',session.full_name);show('#usageAvatar',session.full_name.split(/\s+/).map(x=>x[0]).slice(0,2).join('').toUpperCase());
      const loadUsage=async()=>{try{const state=await window.daylight.request('/v1/app-usage/state');$('#optIn').checked=state.opted_in;const active=state.tracking?'Tracking on while you are clocked in':state.opted_in?'Opted in · waiting for your next shift':'Tracking off';show('#usageState',active);show('#trackingStatus',active);const rows=await window.daylight.request('/v1/app-usage');$('#usageRows').innerHTML=rows.map(r=>`<tr><td>${escapeHtml(r.app_name)}</td><td>${escapeHtml(r.process_name)}</td><td>${new Date(r.started_at).toLocaleString()}</td><td>${Math.floor(r.duration_seconds/60)}m ${r.duration_seconds%60}s</td></tr>`).join('')||'<tr><td colspan="4">No recent app usage records.</td></tr>'}catch(error){show('#usageRows',error.message)}};
      $('#optIn')?.addEventListener('change',async()=>{try{await window.daylight.request('/v1/app-usage/consent','POST',{opted_in:$('#optIn').checked});await loadUsage()}catch(error){show('#usageState',error.message)}});
      $('#refreshUsage')?.addEventListener('click',loadUsage);await loadUsage();return;
    }
    if (file === 'attendance.html' || file === 'index.html') {
      try {
        const state = await window.daylight.request('/v1/attendance/active');
        const attendance = state.attendance;
        if (attendance && $('#checkBtn')) {
          $('#checkBtn').textContent = 'Check out'; $('#breakBtn').disabled = false;
          setText('#statusText', attendance.current_break ? 'On break' : 'Checked in');
          window.daylight.request('/v1/app-usage/state').then(x => {
            const indicator = $('#trackingIndicator');
            if (indicator) indicator.textContent = x.tracking ? 'App tracking is on' : 'App tracking is off';
          }).catch(() => {});
        }
        const history = await window.daylight.request(`/v1/attendance/history?from=${today}&to=${today}`);
        setText('#liveStatus', attendance ? 'Checked in' : 'Ready to start');
        setText('#clockCopy', attendance ? 'You’re checked in · have a good shift' : 'You haven’t checked in yet');
        if (file === 'index.html') {
          const link = document.createElement('a'); link.href = 'attendance.html'; link.textContent = 'Open attendance';
          link.className = 'text-link'; $('#activityList')?.prepend(link);
        }
        if (file === 'attendance.html' && Array.isArray(history.records) && $('#historyRows')) {
          // The existing mock remains as a useful visual fallback when a day has no rows.
        }
      } catch (error) { console.warn('Attendance could not be refreshed:', error.message); }
    }
    if (file === 'index.html') {
      const attendanceButton = $('#checkBtn');
      attendanceButton?.addEventListener('click', async event => {
        event.stopImmediatePropagation();
        try {
          const active = await window.daylight.request('/v1/attendance/active');
          await window.daylight.request(active.attendance ? '/v1/attendance/check-out' : '/v1/attendance/check-in', 'POST', {});
          location.reload();
        } catch (error) { alertError(error.message); }
      }, true);
    }
    if (file === 'attendance.html') {
      $('#checkBtn')?.addEventListener('click', async event => {
        event.stopImmediatePropagation();
        try {
          const active = await window.daylight.request('/v1/attendance/active');
          await window.daylight.request(active.attendance ? '/v1/attendance/check-out' : '/v1/attendance/check-in', 'POST', {});
          location.reload();
        } catch (error) { alertError(error.message); }
      }, true);
      $('#breakBtn')?.addEventListener('click', async event => {
        event.stopImmediatePropagation();
        try {
          const active = await window.daylight.request('/v1/attendance/active');
          await window.daylight.request(active.attendance?.current_break ? '/v1/attendance/breaks/end' : '/v1/attendance/breaks/start', 'POST', {});
          location.reload();
        } catch (error) { alertError(error.message); }
      }, true);
    }
    const notifyButton = $('#notifications') || $('#notificationBtn');
    notifyButton?.addEventListener('click', async () => {
      try {
        const result = await window.daylight.request('/v1/notifications');
        for (const item of (result.notifications || []).slice(0, 3)) await window.daylight.notify(item.title, item.body);
      } catch (error) { console.warn(error); }
    }, true);
  };
  const escapeHtml = value => String(value ?? '').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', () => run().catch(error => console.error(error)));
  else run().catch(error => console.error(error));
})();
