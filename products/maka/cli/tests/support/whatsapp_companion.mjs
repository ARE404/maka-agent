import { connect } from 'node:net';

const socket = connect(process.env.MAKA_WHATSAPP_PERSONAL_TEST_SOCKET);
socket.on('error', (error) => {
  console.error(error);
  process.exitCode = 1;
  process.stdin.destroy();
});
socket.on('connect', () => {
  process.stdin.pipe(socket);
  socket.pipe(process.stdout);
});
socket.on('end', () => process.stdin.destroy());
