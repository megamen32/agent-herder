const { chromium } = require("playwright");
(async () => {
    const browser = await chromium.launch({channel:"chrome", args:["--no-sandbox"]});
    const page = await browser.newPage({viewport:{width:1440,height:900},deviceScaleFactor:1});
    try {
        await page.route("**/*", route => new URL(route.request().url()).origin === process.argv[2] ? route.continue() : route.abort());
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
        await page.screenshot({path:process.argv[3]});
    } catch (error) {
        await page.screenshot({path:process.argv[3]+".failed.png"});
        throw error;
    } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1;});
