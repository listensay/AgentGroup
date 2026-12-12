import { useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Moon, RotateCw, Sun } from "lucide-react";

import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Table, TableBody, TableCell, TableHead, TableRow } from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cliTools, type CliId } from "@/lib/cli";
import { ReleaseHistory, UpdateSettings } from "@/components/update-settings";
import type { UpdatesStore } from "@/lib/updates";

const statuses = {
  installed: { label: "已安装", variant: "green" },
  missing: { label: "未安装", variant: "secondary" },
  unknown: { label: "检测失败", variant: "destructive" },
} as const;
type CliReport = Record<CliId, keyof typeof statuses>;

interface SettingsProps {
  navigation: ReactNode;
  dark: boolean;
  onThemeChange: (dark: boolean) => void;
  updates: UpdatesStore;
}

export function SettingsPage({ navigation, dark, onThemeChange, updates }: SettingsProps) {
  const [detection, setDetection] = useState<CliReport | "idle" | "checking" | "failed">("idle");

  async function detect() {
    if (detection === "checking") return;
    setDetection("checking");
    try {
      setDetection(await invoke<CliReport>("detect_cli_environment"));
    } catch {
      setDetection("failed");
    }
  }

  return (
    <ScrollArea className="min-h-0 min-w-0">
      <Tabs className="mx-auto w-full max-w-[1060px] px-inset pt-5 pb-8" defaultValue={updates.report?.available ? "updates" : "basic"}
        onValueChange={(value) => { if (value === "environment") void detect(); }}>
        <div className="mb-4 flex items-center gap-2 border-b border-separator">
          {navigation}
          <TabsList variant="line" aria-label="设置" className="min-w-0 flex-1 justify-start overflow-x-auto px-0">
            <TabsTrigger value="basic" className="flex-none px-3">基础设置</TabsTrigger>
            <TabsTrigger value="environment" className="flex-none px-3">环境</TabsTrigger>
            <TabsTrigger value="updates" className="flex-none px-3">软件更新{updates.report?.available && <span className="size-2 rounded-full bg-cobalt" aria-label="有新版本" role="img" />}</TabsTrigger>
            <TabsTrigger value="history" className="flex-none px-3">更新记录</TabsTrigger>
          </TabsList>
        </div>
        <TabsContent value="basic">
          <Card className="flex-row flex-wrap items-center justify-between gap-3 border border-separator p-4">
            <h2 className="font-sans text-body-sm font-semibold" id="theme-title">外观主题</h2>
            <RadioGroup aria-labelledby="theme-title" orientation="horizontal" className="flex gap-1 rounded-md border border-separator bg-background p-1"
              value={dark ? "dark" : "light"} onValueChange={(value) => onThemeChange(value === "dark")}>
              <Label className="cursor-pointer gap-1.5 rounded-nav px-2.5 py-2 has-data-[state=checked]:bg-accent [&>svg]:size-4" htmlFor="theme-light"><RadioGroupItem id="theme-light" value="light" /><Sun aria-hidden="true" />浅色</Label>
              <Label className="cursor-pointer gap-1.5 rounded-nav px-2.5 py-2 has-data-[state=checked]:bg-accent [&>svg]:size-4" htmlFor="theme-dark"><RadioGroupItem id="theme-dark" value="dark" /><Moon aria-hidden="true" />深色</Label>
            </RadioGroup>
          </Card>
        </TabsContent>
        <TabsContent value="updates"><UpdateSettings updates={updates} /></TabsContent>
        <TabsContent value="history"><ReleaseHistory updates={updates} /></TabsContent>
        <TabsContent value="environment">
          <div className="mb-3 flex min-h-10 items-center justify-between gap-3">
            <h2 className="font-sans text-body-sm font-semibold">命令行工具</h2>
              <Button type="button" variant="outline" size="sm" disabled={detection === "checking"} onClick={detect}>
                <RotateCw aria-hidden="true" /> {detection === "checking" ? "检测中" : "重新检测"}
              </Button>
          </div>
          <Card className="overflow-hidden border border-separator p-0" aria-live="polite" aria-busy={detection === "checking"}>
            <Table aria-label="命令行工具安装状态">
              <TableBody>
                {cliTools.map(({ command, name }) => {
                  const status = typeof detection === "object" ? statuses[detection[command]] : undefined;
                  return (
                    <TableRow key={command}>
                      <TableHead scope="row" className="px-4 py-3">{name}</TableHead>
                      <TableCell className="px-4 py-3 text-right">
                        {status ? <Badge variant={status.variant}>{status.label}</Badge> : "—"}
                      </TableCell>
                    </TableRow>
                  );
                  })}
                </TableBody>
              </Table>
            </Card>
            {detection === "failed" && (
              <Alert variant="destructive" className="mt-3"><AlertDescription>检测失败，请重试</AlertDescription></Alert>
            )}
          </TabsContent>
        </Tabs>
      </ScrollArea>
  );
}
