import FileIcon from 'lucide-react/dist/esm/icons/file.mjs';
import FileImageIcon from 'lucide-react/dist/esm/icons/file-image.mjs';
import FileArchiveIcon from 'lucide-react/dist/esm/icons/file-archive.mjs';
import FileLockIcon from 'lucide-react/dist/esm/icons/file-lock.mjs';
import FileCogIcon from 'lucide-react/dist/esm/icons/file-cog.mjs';
import DatabaseIcon from 'lucide-react/dist/esm/icons/database.mjs';
import FileSpreadsheetIcon from 'lucide-react/dist/esm/icons/file-spreadsheet.mjs';
import TerminalIcon from 'lucide-react/dist/esm/icons/terminal.mjs';
import {
  SiRust,
  SiJavascript,
  SiTypescript,
  SiReact,
  SiPython,
  SiC,
  SiCplusplus,
  SiGo,
  SiHtml5,
  SiCss,
  SiJson,
  SiMarkdown,
  SiToml,
  SiYaml,
  SiDocker,
  SiGit,
  SiVuedotjs,
  SiSvelte,
  SiPhp,
  SiRuby,
  SiSwift,
  SiKotlin,
} from 'react-icons/si';
import { FaFileWord, FaFilePdf } from 'react-icons/fa';

export function getFileIcon(name: string) {
  const lowerName = name.toLowerCase();

  if (lowerName.endsWith('.lock') || lowerName.includes('-lock')) {
    return <FileLockIcon size={14} color="var(--text-muted)" />;
  }
  if (lowerName === 'dockerfile' || lowerName === '.dockerignore') {
    return <SiDocker size={14} color="#2496ed" />;
  }
  if (lowerName === '.gitignore' || lowerName === '.gitattributes') {
    return <SiGit size={14} color="#f14e32" />;
  }
  if (lowerName.startsWith('.env')) {
    return <FileCogIcon size={14} color="var(--text-muted)" />;
  }

  const ext = name.split('.').pop()?.toLowerCase();
  switch (ext) {
    case 'rs':
      return <SiRust size={14} color="#dea584" />;
    case 'js':
      return <SiJavascript size={14} color="#f7df1e" />;
    case 'ts':
      return <SiTypescript size={14} color="#3178c6" />;
    case 'jsx':
    case 'tsx':
      return <SiReact size={14} color="#61dafb" />;
    case 'py':
      return <SiPython size={14} color="#3776ab" />;
    case 'c':
      return <SiC size={14} color="#a8b9cc" />;
    case 'cpp':
    case 'cc':
      return <SiCplusplus size={14} color="#00599c" />;
    case 'go':
      return <SiGo size={14} color="#00add8" />;
    case 'html':
      return <SiHtml5 size={14} color="#e34f26" />;
    case 'css':
      return <SiCss size={14} color="#1572b6" />;
    case 'json':
      return <SiJson size={14} color="var(--text-muted)" />;
    case 'toml':
      return <SiToml size={14} color="var(--text-muted)" />;
    case 'yaml':
    case 'yml':
      return <SiYaml size={14} color="#cb171e" />;
    case 'vue':
      return <SiVuedotjs size={14} color="#4fc08d" />;
    case 'svelte':
      return <SiSvelte size={14} color="#ff3e00" />;
    case 'php':
      return <SiPhp size={14} color="#777bb4" />;
    case 'rb':
    case 'ruby':
      return <SiRuby size={14} color="#cc342d" />;
    case 'swift':
      return <SiSwift size={14} color="#f05138" />;
    case 'kt':
    case 'kotlin':
      return <SiKotlin size={14} color="#7f52ff" />;
    case 'sh':
    case 'bash':
    case 'zsh':
      return <TerminalIcon size={14} />;
    case 'db':
    case 'sqlite':
    case 'sql':
      return <DatabaseIcon size={14} />;
    case 'md':
      return <SiMarkdown size={14} color="var(--text-muted)" />;
    case 'doc':
    case 'docx':
      return <FaFileWord size={14} color="#2b579a" />;
    case 'pdf':
      return <FaFilePdf size={14} color="#f40f02" />;
    case 'csv':
    case 'xlsx':
    case 'xls':
      return <FileSpreadsheetIcon size={14} color="#107c41" />;
    case 'png':
    case 'jpg':
    case 'jpeg':
    case 'gif':
    case 'svg':
      return <FileImageIcon size={14} />;
    case 'zip':
    case 'tar':
    case 'gz':
      return <FileArchiveIcon size={14} />;
    default:
      return <FileIcon size={14} />;
  }
}
