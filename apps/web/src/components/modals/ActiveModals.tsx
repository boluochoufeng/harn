import { useWorkbench } from "@/state/workbenchStore";
import { AddProjectModal } from "./AddProjectModal";
import { CommandPaletteModal } from "./CommandPaletteModal";
import { DeleteThreadModal } from "./DeleteThreadModal";
import { HandOffModal } from "./HandOffModal";
import { NewWorkspaceModal } from "./NewWorkspaceModal";
import { RemoveProjectModal } from "./RemoveProjectModal";
import { RemoveWorkspaceModal } from "./RemoveWorkspaceModal";
import { SettingsModal } from "./SettingsModal";
import { SshHubModal } from "./SshHubModal";

export function ActiveModals() {
  const wb = useWorkbench();
  const modal = wb.activeModal;
  if (!modal) return null;

  const close = () => wb.setActiveModal((current) => (current === modal ? null : current));

  switch (modal.kind) {
    case "add_project":
      return (
        <AddProjectModal
          key={modal.environmentId}
          environmentId={modal.environmentId}
          onClose={close}
        />
      );
    case "remove_project":
      return (
        <RemoveProjectModal
          key={modal.projectId}
          projectId={modal.projectId}
          onClose={close}
        />
      );
    case "new_workspace":
      return (
        <NewWorkspaceModal
          key={`${modal.projectId}:${modal.parentWorkspaceId ?? ""}`}
          projectId={modal.projectId}
          parentWorkspaceId={modal.parentWorkspaceId}
          onClose={close}
        />
      );
    case "remove_workspace":
      return (
        <RemoveWorkspaceModal
          key={modal.workspaceId}
          workspaceId={modal.workspaceId}
          onClose={close}
        />
      );
    case "ssh_hub":
      return <SshHubModal onClose={close} />;
    case "delete_thread":
      return <DeleteThreadModal key={modal.threadId} threadId={modal.threadId} onClose={close} />;
    case "hand_off":
      return (
        <HandOffModal
          threadId={modal.threadId}
          prefillProviderId={modal.prefillProviderId}
          prefillInstruction={modal.prefillInstruction}
          onClose={close}
        />
      );
    case "command_palette":
      return <CommandPaletteModal onClose={close} />;
    case "settings":
      return (
        <SettingsModal
          key={`${modal.tab ?? "providers"}:${modal.addingProvider ? "add" : "list"}`}
          initialTab={modal.tab}
          initialAddingProvider={modal.addingProvider}
          onClose={close}
        />
      );
  }
}
