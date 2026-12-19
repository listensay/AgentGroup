import { type ReactNode, useState } from "react";

import { RefreshIcon } from "@/components/refresh-icon";

import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Table, TableBody, TableCell, TableHead, TableRow } from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useCliTools, type CliEnvironmentStore } from "@/lib/cli";
import { UpdateSettings } from "@/components/update-settings";
import type { UpdatesStore } from "@/lib/updates";

const statuses = {
  installed: { label: "已安装", variant: "green" },
  missing: { label: "未安装", variant: "secondary" },
  unknown: { label: "检测失败", variant: "destructive" },
} as const;

const settingsTabClass = "h-7 flex-none bg-blue-50 px-2.5 text-caption text-primary data-[state=inactive]:hover:bg-blue-100 data-[state=inactive]:hover:text-primary data-[state=active]:bg-primary data-[state=active]:text-primary-foreground";
const settingsContentClass = "mx-auto w-full max-w-[1060px] px-inset text-caption";

interface SettingsProps {
  navigation: ReactNode;
  updates: UpdatesStore;
  cliEnvironment: CliEnvironmentStore;
}

export function SettingsPage({ navigation, updates, cliEnvironment }: SettingsProps) {
  const cliTools = useCliTools();
  const [tab, setTab] = useState("all");
  const { detection, refresh } = cliEnvironment;

  const environmentSection = (
    <section aria-label="命令行工具">
      <div className="mb-2 flex items-center justify-between gap-3">
        <h2 className="text-caption font-semibold">命令行工具</h2>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          className="size-7"
          disabled={detection === "checking"}
          aria-label={detection === "checking" ? "检测中" : "重新检测"}
          title={detection === "checking" ? "检测中" : "重新检测"}
          onClick={refresh}
        >
          <RefreshIcon spinning={detection === "checking"} />
        </Button>
      </div>
      <Card className="overflow-hidden border border-separator p-0" aria-live="polite" aria-busy={detection === "checking"}>
        <Table aria-label="命令行工具安装状态" className="text-caption">
          <TableBody>
            {cliTools.map(({ command, name }) => {
              const status = typeof detection === "object" ? statuses[detection[command]] : undefined;
              return (
                <TableRow key={command}>
                  <TableHead scope="row" className="px-3">{name}</TableHead>
                  <TableCell className="px-3 text-right">
                    {status ? <Badge variant={status.variant} className="px-2 py-0.5 tracking-normal">{status.label}</Badge> : "—"}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </Card>
      {detection === "failed" && (
        <Alert variant="destructive" className="mt-2"><AlertDescription className="text-caption">检测失败，请重试</AlertDescription></Alert>
      )}
    </section>
  );

  return (
    <ScrollArea className="min-h-0 min-w-0">
      <Tabs className="w-full pb-8" value={tab} onValueChange={setTab}>
        <header data-tauri-drag-region="deep" className="select-none pt-5 pb-1">
          <div className="mx-auto flex max-w-[1060px] items-center gap-2 px-inset">
            {navigation}
            <TabsList data-tauri-drag-region="deep" aria-label="设置" className="min-w-0 flex-1 justify-start gap-1.5 overflow-x-auto bg-transparent p-0">
              <TabsTrigger value="all" className={settingsTabClass}>全部</TabsTrigger>
              <TabsTrigger value="environment" className={settingsTabClass}>环境</TabsTrigger>
              <TabsTrigger value="updates" className={settingsTabClass}>软件更新{updates.report?.available && <span className="size-1.5 rounded-full bg-current" aria-label="有新版本" role="img" />}</TabsTrigger>
            </TabsList>
          </div>
        </header>
        <TabsContent value="all" className={settingsContentClass}>
          <div className="space-y-6">
            {environmentSection}
            <UpdateSettings updates={updates} />
          </div>
        </TabsContent>
        <TabsContent value="updates" className={settingsContentClass}><UpdateSettings updates={updates} /></TabsContent>
        <TabsContent value="environment" className={settingsContentClass}>{environmentSection}</TabsContent>
      </Tabs>
    </ScrollArea>
  );
}
