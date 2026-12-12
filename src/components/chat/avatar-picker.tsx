import { useId, useState } from "react";
import { Shuffle } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Field, FieldLabel } from "@/components/ui/field";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { avatarUrl, botAvatars, randomAvatar } from "@/lib/avatars";
import { Avatar } from "./identity";

export function AvatarPicker({ value, onChange, disabled }: {
  value: number;
  onChange: (avatar: number) => void;
  disabled?: boolean;
}) {
  const id = useId();
  const [expanded, setExpanded] = useState(false);
  return <Field>
    <FieldLabel id={`${id}-label`}>头像</FieldLabel>
    <div className="flex items-center gap-3">
      <Button type="button" variant="ghost" className="size-14 rounded-full p-0" disabled={disabled}
        aria-label="选择头像" aria-expanded={expanded} aria-controls={expanded ? `${id}-choices` : undefined}
        onClick={() => setExpanded((current) => !current)}>
        <Avatar avatar={value} className="size-14" />
      </Button>
      <Button type="button" variant="outline" size="sm" disabled={disabled}
        onClick={() => setExpanded((current) => !current)} aria-expanded={expanded}
        aria-controls={expanded ? `${id}-choices` : undefined}>选择头像</Button>
      <Button type="button" variant="ghost" size="sm" disabled={disabled} onClick={() => onChange(randomAvatar(value))}>
        <Shuffle aria-hidden="true" />随机
      </Button>
    </div>
    {expanded && <RadioGroup id={`${id}-choices`} aria-labelledby={`${id}-label`} value={String(value)}
      disabled={disabled} onValueChange={(next) => onChange(Number(next))}
      className="grid max-h-56 grid-cols-[repeat(auto-fill,minmax(3rem,1fr))] gap-2 overflow-y-auto rounded-nav border border-separator p-2">
      {botAvatars.map((avatar) => <Label key={avatar.id} htmlFor={`${id}-${avatar.id}`}
        className="relative aspect-square cursor-pointer rounded-nav border-2 border-transparent p-0.5 has-data-[state=checked]:border-primary has-focus-visible:outline-2 has-focus-visible:outline-offset-2 has-focus-visible:outline-ring has-disabled:cursor-default has-disabled:opacity-60">
        <RadioGroupItem id={`${id}-${avatar.id}`} value={String(avatar.id)} aria-label={`头像 ${avatar.id}`} className="sr-only" />
        <img src={avatarUrl(avatar.id)} alt="" loading="lazy" className="size-full rounded-[inherit] object-cover" />
      </Label>)}
    </RadioGroup>}
  </Field>;
}
