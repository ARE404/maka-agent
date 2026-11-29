import { copyFile, mkdir } from 'node:fs/promises';
import { join } from 'node:path';
import { COMPONENT_FILES } from '../../products/maka/whatsapp-device/files.mjs';

export async function stageWhatsAppDevice(repositoryRoot, binaryDirectory) {
  const destination = join(binaryDirectory, 'whatsapp-device');
  await mkdir(destination, { recursive: true });
  for (const name of COMPONENT_FILES) {
    await copyFile(
      join(repositoryRoot, 'products/maka/whatsapp-device', name),
      join(destination, name),
    );
  }
  return destination;
}
