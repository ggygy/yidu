#!/usr/bin/env node
// 构建 macOS 桌面小组件扩展(issue #12):widget/*.swift → src-tauri/target/widget/YiduWidget.appex
// 由 tauri.conf.json 的 beforeBuildCommand 调用;tauri.macos.conf.json 的 bundle.macOS.files
// 再把它拷进 译读.app/Contents/PlugIns/。非 macOS 直接跳过。
//
// - 不用 Xcode 工程:swiftc 分别编 arm64 / x86_64 再 lipo 成通用二进制(与 --target 无关,两架构包都能用)
// - 签名:扩展必须带自己的沙盒 + App Group 权限先签好;tauri 签主应用时不带 --deep,不会覆盖它。
//   有 APPLE_SIGNING_IDENTITY(CI 已把证书导入钥匙串)→ Developer ID + hardened runtime + 时间戳(公证要求);
//   否则 ad-hoc(本地构建)。
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

if (process.platform !== "darwin") {
  console.log("[widget] 非 macOS,跳过小组件构建");
  process.exit(0);
}

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const src = join(root, "widget");
const out = join(root, "src-tauri", "target", "widget");
const appex = join(out, "YiduWidget.appex");
const version = JSON.parse(readFileSync(join(root, "src-tauri", "tauri.conf.json"), "utf8")).version;

const run = (cmd, args) => execFileSync(cmd, args, { stdio: ["ignore", "inherit", "inherit"] });
const capture = (cmd, args) => execFileSync(cmd, args, { encoding: "utf8" }).trim();

rmSync(appex, { recursive: true, force: true });
mkdirSync(join(appex, "Contents", "MacOS"), { recursive: true });

const sdk = capture("xcrun", ["--sdk", "macosx", "--show-sdk-path"]);
const sources = ["YiduWidget.swift"].map((f) => join(src, f));
const slices = [];
for (const arch of ["arm64", "x86_64"]) {
  const bin = join(out, `YiduWidget-${arch}`);
  run("xcrun", [
    "swiftc",
    "-sdk", sdk,
    "-target", `${arch}-apple-macos12.0`,
    "-swift-version", "5",
    "-O",
    "-parse-as-library",
    "-application-extension",
    "-module-name", "YiduWidget",
    "-framework", "WidgetKit",
    "-framework", "SwiftUI",
    // 扩展的入口必须是 Foundation 的 NSExtensionMain(Xcode 对 app-extension 目标默认这么链接):
    // 它先初始化扩展运行时,再调到 Swift 的 @main。直接以 Swift main 为入口时,
    // WidgetKit 启动即在 ExtensionFoundation 里 brk 崩溃(_EXRunningExtension._shared),小组件库里看不到。
    "-Xlinker", "-e", "-Xlinker", "_NSExtensionMain",
    ...sources,
    "-o", bin,
  ]);
  slices.push(bin);
}
const exe = join(appex, "Contents", "MacOS", "YiduWidget");
run("lipo", ["-create", ...slices, "-output", exe]);
for (const s of slices) rmSync(s, { force: true });
// 防回归:入口没链到 NSExtensionMain 的扩展能签名能打包,但系统一启动就崩
for (const arch of ["arm64", "x86_64"]) {
  if (!capture("nm", ["-u", "-arch", arch, exe]).split("\n").some((l) => l.trim() === "_NSExtensionMain")) {
    throw new Error(`[widget] ${arch} 切片未以 _NSExtensionMain 为入口`);
  }
}

writeFileSync(
  join(appex, "Contents", "Info.plist"),
  readFileSync(join(src, "Info.plist"), "utf8").replaceAll("__VERSION__", version),
);

const identity = process.env.APPLE_SIGNING_IDENTITY?.trim() || "-";
const signArgs = ["--force", "--sign", identity, "--entitlements", join(src, "YiduWidget.entitlements")];
if (identity !== "-") signArgs.push("--options", "runtime", "--timestamp");
run("codesign", [...signArgs, appex]);
run("codesign", ["--verify", "--strict", appex]);
console.log(`[widget] ${appex}(v${version},签名:${identity === "-" ? "ad-hoc" : identity})`);
