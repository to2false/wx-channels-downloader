import { expect, open, test } from "nsh/test";

test("下载列表和服务管理可以切换，打开服务页面不会启动代理", async () => {
  const app = await open(".", { platform: "macos", width: 980, height: 650 });
  expect(app.texts()).toContain("全部任务");
  await app.waitFor("内置下载可用");
  await app.press("＋ 新建任务");
  await app.type("download-url", "file:///tmp/sample");
  await app.press("加入队列");
  await app.waitFor("请填写 HTTP 或 HTTPS 文件直链");
  await app.press("取消");
  await app.press("已发现视频");
  await app.waitFor("开启微信模式");
  await app.waitFor("连接本机服务");
  await app.press("管理下载服务");
  await app.waitFor("微信模式");
  await app.press("已暂停");
  expect(app.texts()).toContain("暂停的任务");
  await app.press("服务管理");
  expect(app.texts()).toContain("微信模式");
  expect(app.texts()).toContain("系统代理");
  expect(app.texts()).toContain("未接管");
  expect(app.texts()).toContain("开启微信模式");
  await app.press("运行日志");
  expect(app.texts()).toContain("本次会话");
  await app.press("全部任务");
  expect(app.texts()).toContain("下载任务");
});

test("关闭窗口后驻留，重新打开后可以退出", async () => {
  const app = await open(".", { platform: "macos", width: 780, height: 520 });
  const main = app.window("main");
  await main.pressClose();
  expect(main.state()?.visible).toBe(false);
  expect(app.quit()).toBe(false);
  await app.reopen();
  expect(main.state()?.visible).toBe(true);
  await app.quitRequest();
  await app.waitUntil(() => app.quit());
});
