const { chromium } = require("playwright");
(async () => {
    const browser = await chromium.launch({channel:"chrome", args:["--no-sandbox"]});
    const page = await browser.newPage({viewport:{width:1440,height:900},deviceScaleFactor:1});
    try {
        await page.route("**/*", route => new URL(route.request().url()).origin === process.argv[2] ? route.continue() : route.abort());
        if (!process.argv[4]) await page.route(process.argv[2]+"/api/fleet/chats?*", route => {
            const url = new URL(route.request().url());
            url.searchParams.set("limit", "1");
            return route.continue({url: url.href});
        });
        if(process.argv[4]==="forward") await page.setExtraHTTPHeaders({"X-Owner-Email":"owner@example.invalid"});
        await page.addInitScript(() => localStorage.setItem("agent-herder.layout", JSON.stringify({listFilter:"all"})));
        await page.goto(process.argv[2],{waitUntil:"domcontentloaded"});
        await page.getByText("HTTP fixture session",{exact:true}).first().waitFor();
        await page.getByText("HTTP fixture session",{exact:true}).first().click();
        await page.getByText(process.argv[4]==="forward"?"Fixture reply to first":"Fixture reply to third",{exact:true}).first().waitFor();
        const composer=page.locator(".composer textarea");
        await composer.fill("browser message");
        await composer.press("Control+Enter");
        await page.getByText("Fixture reply to browser message",{exact:true}).first().waitFor();
        await page.getByText("Fixture reply to browser message",{exact:true}).first().scrollIntoViewIfNeeded();
        if (!process.argv[4]) {
            await page.locator('.chat-filter-toggle').click();
            await page.locator('.session-settings select').filter({has:page.locator('option[value="recent"]')}).selectOption('all',{timeout:3000});
            await page.locator('.chat-filter-toggle').click();
            const more = page.getByRole('button',{name:/Догрузить ещё с сервера/});
            const next = page.waitForResponse(r=>r.url().includes('/api/fleet/chats?') && new URL(r.url()).searchParams.has('cursor'));
            await more.click();
            const second = await (await next).json();
            if(second.sessions.length!==1 || second.sessions[0].id!=='http-session-2' || second.nextCursor!==null) throw Error('bad second page');
            await page.getByText('HTTP fixture session 2',{exact:true}).first().click();
            await page.getByText('Fixture reply to older',{exact:true}).first().waitFor();
            if(await page.getByText('Fixture reply to browser message',{exact:true}).count()) throw Error('mixed history');
            console.log('Chrome: current history, send/reply, load more, terminal page and isolated older history passed');
        }
        await page.screenshot({path:process.argv[3]});
    } catch (error) {
        await page.screenshot({path:process.argv[3]+".failed.png"});
        throw error;
    } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1;});
