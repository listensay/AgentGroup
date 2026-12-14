import { useId, useState } from "react";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Label } from "@/components/ui/label";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import { avatarUrl, botAvatars } from "@/lib/avatars";
import { Avatar } from "./identity";

export function AvatarPicker({ value, onChange, disabled }: {
  value: number;
  onChange: (avatar: number) => void;
  disabled?: boolean;
}) {
  const id = useId();
  const [expanded, setExpanded] = useState(false);
  return <Field>
    <div className="flex justify-center">
      <Button type="button" variant="ghost" className="size-20 cursor-pointer rounded-full border-0 p-0 hover:bg-transparent" disabled={disabled}
        aria-label="选择头像" title="选择头像" aria-expanded={expanded} aria-controls={expanded ? `${id}-choices` : undefined}
        onClick={() => setExpanded((current) => !current)}>
        <Avatar avatar={value} className="size-full" />
      </Button>
    </div>
    {expanded && <RadioGroup id={`${id}-choices`} aria-label="头像" value={String(value)}
      disabled={disabled} onValueChange={(next) => onChange(Number(next))}
      className="max-h-[266px] grid-cols-[repeat(auto-fill,3.5rem)] auto-rows-[3.5rem] justify-evenly gap-1.5 overflow-y-auto rounded-nav border border-separator p-2">
      {botAvatars.map((avatar) => <Label key={avatar.id} htmlFor={`${id}-${avatar.id}`}
        className="relative size-full cursor-pointer rounded-nav border-2 border-transparent p-0.5 has-data-[state=checked]:border-primary has-focus-visible:outline-2 has-focus-visible:outline-offset-2 has-focus-visible:outline-ring has-disabled:cursor-default has-disabled:opacity-60">
        <RadioGroupItem id={`${id}-${avatar.id}`} value={String(avatar.id)} aria-label={`头像 ${avatar.id}`} className="sr-only" />
        <img src={avatarUrl(avatar.id)} alt="" loading="lazy" className="size-full rounded-[inherit] object-cover" />
      </Label>)}
    </RadioGroup>}
  </Field>;
}
